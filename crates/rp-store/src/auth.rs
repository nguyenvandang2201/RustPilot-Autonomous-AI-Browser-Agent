//! Accounts, sessions, API tokens and the append-only audit log.
//!
//! The store keeps only what it is given: password hashes are made by the server (argon2id),
//! and session ids and API tokens arrive already hashed with [`sha256_hex`].

use rp_protocol::{AuditEntry, AuditPage, Role, TokenInfo};
use sha2::{Digest as _, Sha256};
use sqlx::Row as _;

use crate::store::{Result, Store, i64_of, u64_of};

/// The SHA-256 of `data`, in lowercase hex.
#[must_use]
pub fn sha256_hex(data: &[u8]) -> String {
    Sha256::digest(data)
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect()
}

/// A local account.
#[derive(Clone, PartialEq, Eq)]
pub struct UserRecord {
    pub username: String,
    /// argon2id, PHC string.
    pub password_hash: String,
    pub role: Role,
    pub created_ms: u64,
    pub disabled: bool,
}

impl std::fmt::Debug for UserRecord {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("UserRecord")
            .field("username", &self.username)
            .field("role", &self.role)
            .field("created_ms", &self.created_ms)
            .field("disabled", &self.disabled)
            .finish_non_exhaustive()
    }
}

/// Who a session or a token belongs to.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Principal {
    pub username: String,
    /// The role it acts with: the user's role, or less for a token.
    pub role: Role,
    /// The token's name when it came from an API token.
    pub token: Option<String>,
    /// The session's CSRF token when it came from a session cookie.
    pub csrf_token: Option<String>,
}

impl Principal {
    /// How the audit log names it.
    #[must_use]
    pub fn actor(&self) -> String {
        match &self.token {
            Some(t) => format!("{} (token {t})", self.username),
            None => self.username.clone(),
        }
    }
}

fn role_of(s: &str) -> Role {
    // An unknown role in the database grants the least.
    Role::parse(s).unwrap_or(Role::Viewer)
}

fn user_of(r: &sqlx::any::AnyRow) -> Result<UserRecord> {
    Ok(UserRecord {
        username: r.try_get("username")?,
        password_hash: r.try_get("password_hash")?,
        role: role_of(&r.try_get::<String, _>("role")?),
        created_ms: u64_of(r.try_get("created_ms")?),
        disabled: r.try_get::<i64, _>("disabled")? != 0,
    })
}

fn entry_of(r: &sqlx::any::AnyRow) -> Result<AuditEntry> {
    Ok(AuditEntry {
        id: r.try_get("id")?,
        ts_ms: u64_of(r.try_get("ts_ms")?),
        actor: r.try_get("actor")?,
        action: r.try_get("action")?,
        task_id: r.try_get("task_id")?,
        detail: r.try_get("detail")?,
    })
}

/// The hash of an audit row: chained to the previous row's.
fn audit_hash(prev: &str, e: &AuditEntry) -> String {
    let mut h = Sha256::new();
    for part in [
        prev,
        &e.id.to_string(),
        &e.ts_ms.to_string(),
        &e.actor,
        &e.action,
        e.task_id.as_deref().unwrap_or(""),
        &e.detail,
    ] {
        h.update(part.len().to_le_bytes());
        h.update(part.as_bytes());
    }
    h.finalize().iter().map(|b| format!("{b:02x}")).collect()
}

/// A new API token's row.
#[derive(Debug, Clone)]
pub struct NewToken<'a> {
    pub id: &'a str,
    pub name: &'a str,
    pub username: &'a str,
    pub role: Role,
    pub token_sha256: &'a str,
    pub created_ms: u64,
}

impl Store {
    // ---- users -------------------------------------------------------------------------

    /// Adds an account; false when the name is taken.
    pub async fn create_user(
        &self,
        username: &str,
        password_hash: &str,
        role: Role,
        created_ms: u64,
    ) -> Result<bool> {
        let done = self
            .q(
                "INSERT INTO users (username, password_hash, role, created_ms) VALUES (?, ?, ?, ?) \
             ON CONFLICT (username) DO NOTHING",
            )
            .bind(username)
            .bind(password_hash)
            .bind(role.as_str())
            .bind(i64_of(created_ms))
            .execute(&self.pool)
            .await?;
        Ok(done.rows_affected() == 1)
    }

    pub async fn user(&self, username: &str) -> Result<Option<UserRecord>> {
        let row = self
            .q(
                "SELECT username, password_hash, role, created_ms, disabled FROM users \
             WHERE username = ?",
            )
            .bind(username)
            .fetch_optional(&self.pool)
            .await?;
        row.as_ref().map(user_of).transpose()
    }

    pub async fn users(&self) -> Result<Vec<UserRecord>> {
        let rows = self
            .q(
                "SELECT username, password_hash, role, created_ms, disabled FROM users \
             ORDER BY username",
            )
            .fetch_all(&self.pool)
            .await?;
        rows.iter().map(user_of).collect()
    }

    pub async fn count_users(&self) -> Result<u64> {
        let n: i64 = self
            .q("SELECT COUNT(*) FROM users")
            .fetch_one(&self.pool)
            .await?
            .try_get(0)?;
        Ok(u64_of(n))
    }

    /// Changes the password and ends the user's sessions. False when there is no such user.
    pub async fn set_password(&self, username: &str, password_hash: &str) -> Result<bool> {
        let mut tx = self.pool.begin().await?;
        let done = self
            .q("UPDATE users SET password_hash = ? WHERE username = ?")
            .bind(password_hash)
            .bind(username)
            .execute(&mut *tx)
            .await?;
        self.q("DELETE FROM sessions WHERE username = ?")
            .bind(username)
            .execute(&mut *tx)
            .await?;
        tx.commit().await?;
        Ok(done.rows_affected() == 1)
    }

    /// Changes the role. Tokens keep theirs but never act above the user's.
    pub async fn set_role(&self, username: &str, role: Role) -> Result<bool> {
        let done = self
            .q("UPDATE users SET role = ? WHERE username = ?")
            .bind(role.as_str())
            .bind(username)
            .execute(&self.pool)
            .await?;
        Ok(done.rows_affected() == 1)
    }

    /// Removes the account with its sessions and tokens.
    pub async fn delete_user(&self, username: &str) -> Result<bool> {
        let mut tx = self.pool.begin().await?;
        for sql in [
            "DELETE FROM sessions WHERE username = ?",
            "DELETE FROM api_tokens WHERE username = ?",
        ] {
            self.q(sql).bind(username).execute(&mut *tx).await?;
        }
        let done = self
            .q("DELETE FROM users WHERE username = ?")
            .bind(username)
            .execute(&mut *tx)
            .await?;
        tx.commit().await?;
        Ok(done.rows_affected() == 1)
    }

    // ---- sessions ----------------------------------------------------------------------

    pub async fn create_session(
        &self,
        id_sha256: &str,
        username: &str,
        csrf_token: &str,
        now_ms: u64,
        expires_ms: u64,
    ) -> Result<()> {
        self.q(
            "INSERT INTO sessions (id_sha256, username, csrf_token, created_ms, expires_ms, \
             last_seen_ms) VALUES (?, ?, ?, ?, ?, ?)",
        )
        .bind(id_sha256)
        .bind(username)
        .bind(csrf_token)
        .bind(i64_of(now_ms))
        .bind(i64_of(expires_ms))
        .bind(i64_of(now_ms))
        .execute(&self.pool)
        .await?;
        Ok(())
    }

    /// The live session with this id hash, if its user still exists and is enabled.
    pub async fn session(&self, id_sha256: &str, now_ms: u64) -> Result<Option<Principal>> {
        let row = self
            .q("SELECT s.username, s.csrf_token, u.role FROM sessions s \
             JOIN users u ON u.username = s.username \
             WHERE s.id_sha256 = ? AND s.expires_ms > ? AND u.disabled = 0")
            .bind(id_sha256)
            .bind(i64_of(now_ms))
            .fetch_optional(&self.pool)
            .await?;
        let Some(r) = row else { return Ok(None) };
        self.q("UPDATE sessions SET last_seen_ms = ? WHERE id_sha256 = ?")
            .bind(i64_of(now_ms))
            .bind(id_sha256)
            .execute(&self.pool)
            .await?;
        Ok(Some(Principal {
            username: r.try_get("username")?,
            role: role_of(&r.try_get::<String, _>("role")?),
            token: None,
            csrf_token: Some(r.try_get("csrf_token")?),
        }))
    }

    pub async fn delete_session(&self, id_sha256: &str) -> Result<()> {
        self.q("DELETE FROM sessions WHERE id_sha256 = ?")
            .bind(id_sha256)
            .execute(&self.pool)
            .await?;
        Ok(())
    }

    /// Removes expired sessions; returns how many.
    pub async fn delete_expired_sessions(&self, now_ms: u64) -> Result<u64> {
        let done = self
            .q("DELETE FROM sessions WHERE expires_ms <= ?")
            .bind(i64_of(now_ms))
            .execute(&self.pool)
            .await?;
        Ok(done.rows_affected())
    }

    // ---- API tokens --------------------------------------------------------------------

    pub async fn create_token(&self, t: &NewToken<'_>) -> Result<()> {
        self.q(
            "INSERT INTO api_tokens (id, name, username, role, token_sha256, created_ms) \
             VALUES (?, ?, ?, ?, ?, ?)",
        )
        .bind(t.id)
        .bind(t.name)
        .bind(t.username)
        .bind(t.role.as_str())
        .bind(t.token_sha256)
        .bind(i64_of(t.created_ms))
        .execute(&self.pool)
        .await?;
        Ok(())
    }

    /// The principal of a live token; marks it used.
    pub async fn token(&self, token_sha256: &str, now_ms: u64) -> Result<Option<Principal>> {
        let row = self
            .q(
                "SELECT t.id, t.name, t.username, t.role, u.role AS user_role FROM api_tokens t \
             JOIN users u ON u.username = t.username \
             WHERE t.token_sha256 = ? AND t.revoked_ms IS NULL AND u.disabled = 0",
            )
            .bind(token_sha256)
            .fetch_optional(&self.pool)
            .await?;
        let Some(r) = row else { return Ok(None) };
        let id: String = r.try_get("id")?;
        self.q("UPDATE api_tokens SET last_used_ms = ? WHERE id = ?")
            .bind(i64_of(now_ms))
            .bind(&id)
            .execute(&self.pool)
            .await?;
        let token_role = role_of(&r.try_get::<String, _>("role")?);
        let user_role = role_of(&r.try_get::<String, _>("user_role")?);
        Ok(Some(Principal {
            username: r.try_get("username")?,
            // A token never acts above its user, even after the user was demoted.
            role: token_role.min(user_role),
            token: Some(r.try_get("name")?),
            csrf_token: None,
        }))
    }

    /// Live tokens, of one user or of everyone.
    pub async fn tokens(&self, username: Option<&str>) -> Result<Vec<TokenInfo>> {
        let rows = self
            .q(
                "SELECT id, name, username, role, created_ms, last_used_ms FROM api_tokens \
             WHERE revoked_ms IS NULL AND (? IS NULL OR username = ?) ORDER BY created_ms",
            )
            .bind(username)
            .bind(username)
            .fetch_all(&self.pool)
            .await?;
        rows.iter()
            .map(|r| {
                Ok(TokenInfo {
                    id: r.try_get("id")?,
                    name: r.try_get("name")?,
                    username: r.try_get("username")?,
                    role: role_of(&r.try_get::<String, _>("role")?),
                    created_ms: u64_of(r.try_get("created_ms")?),
                    last_used_ms: r.try_get::<Option<i64>, _>("last_used_ms")?.map(u64_of),
                    token: None,
                })
            })
            .collect()
    }

    /// Revokes a token (of `username` only, when given). False when there was none.
    pub async fn revoke_token(
        &self,
        id: &str,
        username: Option<&str>,
        now_ms: u64,
    ) -> Result<bool> {
        let done = self
            .q(
                "UPDATE api_tokens SET revoked_ms = ? WHERE id = ? AND revoked_ms IS NULL \
             AND (? IS NULL OR username = ?)",
            )
            .bind(i64_of(now_ms))
            .bind(id)
            .bind(username)
            .bind(username)
            .execute(&self.pool)
            .await?;
        Ok(done.rows_affected() == 1)
    }

    // ---- audit log ---------------------------------------------------------------------

    /// Appends one line to the audit log and returns its id.
    pub async fn audit(
        &self,
        ts_ms: u64,
        actor: &str,
        action: &str,
        task_id: Option<&str>,
        detail: &str,
    ) -> Result<i64> {
        // One writer at a time, so each row chains to the one before it. The last row is
        // kept in memory: a read followed by a write in one transaction would fail while the
        // event writer commits.
        let mut last = self.audit_lock.lock().await;
        let mut attempts = 0;
        loop {
            let (prev_id, prev_hash) = match last.clone() {
                Some(l) => l,
                None => self.last_audit().await?,
            };
            let entry = AuditEntry {
                id: prev_id + 1,
                ts_ms,
                actor: actor.to_owned(),
                action: action.to_owned(),
                task_id: task_id.map(str::to_owned),
                detail: detail.to_owned(),
            };
            let hash = audit_hash(&prev_hash, &entry);
            let done = self
                .q(
                    "INSERT INTO audit_log (id, ts_ms, actor, action, task_id, detail, hash) \
                 VALUES (?, ?, ?, ?, ?, ?, ?) ON CONFLICT (id) DO NOTHING",
                )
                .bind(entry.id)
                .bind(i64_of(ts_ms))
                .bind(actor)
                .bind(action)
                .bind(task_id)
                .bind(detail)
                .bind(&hash)
                .execute(&self.pool)
                .await?;
            if done.rows_affected() == 1 {
                *last = Some((entry.id, hash));
                return Ok(entry.id);
            }
            // Another process (the CLI) appended meanwhile: chain to its row instead.
            attempts += 1;
            if attempts > 3 {
                return Err(sqlx::Error::Protocol("the audit log keeps changing".into()).into());
            }
            *last = None;
        }
    }

    async fn last_audit(&self) -> Result<(i64, String)> {
        let row = self
            .q("SELECT id, hash FROM audit_log ORDER BY id DESC LIMIT 1")
            .fetch_optional(&self.pool)
            .await?;
        Ok(match row {
            Some(r) => (r.try_get("id")?, r.try_get("hash")?),
            None => (0, String::new()),
        })
    }

    /// Newest first: entries with `id < before`, of one task when given.
    pub async fn audit_page(
        &self,
        task_id: Option<&str>,
        before: Option<i64>,
        limit: u32,
    ) -> Result<AuditPage> {
        let limit = limit.clamp(1, 1000);
        let rows = self
            .q(
                "SELECT id, ts_ms, actor, action, task_id, detail FROM audit_log \
             WHERE (? IS NULL OR task_id = ?) AND id < ? ORDER BY id DESC LIMIT ?",
            )
            .bind(task_id)
            .bind(task_id)
            .bind(before.unwrap_or(i64::MAX))
            .bind(i64::from(limit) + 1)
            .fetch_all(&self.pool)
            .await?;
        let mut entries = rows.iter().map(entry_of).collect::<Result<Vec<_>>>()?;
        let next_before = if entries.len() > limit as usize {
            entries.truncate(limit as usize);
            entries.last().map(|e| e.id)
        } else {
            None
        };
        Ok(AuditPage {
            entries,
            next_before,
        })
    }

    /// Oldest first, from `after` on (for exports).
    pub async fn audit_after(&self, after: i64, limit: u32) -> Result<Vec<AuditEntry>> {
        let rows = self
            .q(
                "SELECT id, ts_ms, actor, action, task_id, detail FROM audit_log \
             WHERE id > ? ORDER BY id LIMIT ?",
            )
            .bind(after)
            .bind(i64::from(limit.clamp(1, 10_000)))
            .fetch_all(&self.pool)
            .await?;
        rows.iter().map(entry_of).collect()
    }

    /// Checks the hash chain; returns the id of the first row that does not match, if any.
    pub async fn verify_audit(&self) -> Result<Option<i64>> {
        let mut prev = String::new();
        let mut after = 0;
        loop {
            let rows = self
                .q(
                    "SELECT id, ts_ms, actor, action, task_id, detail, hash FROM audit_log \
                 WHERE id > ? ORDER BY id LIMIT 1000",
                )
                .bind(after)
                .fetch_all(&self.pool)
                .await?;
            if rows.is_empty() {
                return Ok(None);
            }
            for r in &rows {
                let e = entry_of(r)?;
                let hash: String = r.try_get("hash")?;
                if audit_hash(&prev, &e) != hash {
                    return Ok(Some(e.id));
                }
                prev = hash;
                after = e.id;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used, clippy::expect_used)]

    use super::*;

    async fn store() -> (Store, tempfile::TempDir) {
        let dir = tempfile::tempdir().unwrap();
        let s = Store::open_in_memory(dir.path().join("a")).await.unwrap();
        (s, dir)
    }

    #[tokio::test]
    async fn users_sessions_and_tokens() {
        let (s, _dir) = store().await;
        assert!(
            s.create_user("an", "$argon2id$x", Role::Operator, 1)
                .await
                .unwrap()
        );
        assert!(
            !s.create_user("an", "$argon2id$y", Role::Admin, 2)
                .await
                .unwrap()
        );
        assert_eq!(s.count_users().await.unwrap(), 1);
        let u = s.user("an").await.unwrap().unwrap();
        assert_eq!(u.role, Role::Operator);
        assert!(
            !format!("{u:?}").contains("argon2"),
            "the hash is not in Debug"
        );

        s.create_session("sid", "an", "csrf", 10, 100)
            .await
            .unwrap();
        let p = s.session("sid", 50).await.unwrap().unwrap();
        assert_eq!(p.role, Role::Operator);
        assert_eq!(p.csrf_token.as_deref(), Some("csrf"));
        assert!(s.session("sid", 100).await.unwrap().is_none(), "expired");
        assert!(s.session("other", 50).await.unwrap().is_none());

        s.create_token(&NewToken {
            id: "t1",
            name: "ci",
            username: "an",
            role: Role::Admin,
            token_sha256: "th",
            created_ms: 5,
        })
        .await
        .unwrap();
        let p = s.token("th", 60).await.unwrap().unwrap();
        assert_eq!(p.role, Role::Operator, "a token never acts above its user");
        assert_eq!(p.actor(), "an (token ci)");
        assert_eq!(
            s.tokens(Some("an")).await.unwrap()[0].last_used_ms,
            Some(60)
        );
        assert!(!s.revoke_token("t1", Some("bob"), 70).await.unwrap());
        assert!(s.revoke_token("t1", Some("an"), 70).await.unwrap());
        assert!(s.token("th", 80).await.unwrap().is_none());

        // A new password ends the sessions.
        assert!(s.set_password("an", "$argon2id$z").await.unwrap());
        assert!(s.session("sid", 50).await.unwrap().is_none());

        s.create_session("sid2", "an", "c", 10, 100).await.unwrap();
        assert!(s.delete_user("an").await.unwrap());
        assert!(s.session("sid2", 50).await.unwrap().is_none());
        assert!(s.tokens(None).await.unwrap().is_empty());
    }

    #[tokio::test]
    async fn the_audit_log_is_append_only_and_chained() {
        let (s, _dir) = store().await;
        for i in 0..5 {
            s.audit(
                i,
                "an",
                "approval.approved",
                Some("task-1"),
                &format!("call c{i}"),
            )
            .await
            .unwrap();
        }
        s.audit(9, "system", "server.started", None, "")
            .await
            .unwrap();
        assert_eq!(s.verify_audit().await.unwrap(), None);

        let page = s.audit_page(None, None, 4).await.unwrap();
        assert_eq!(page.entries.len(), 4);
        assert_eq!(page.entries[0].action, "server.started");
        let rest = s.audit_page(None, page.next_before, 4).await.unwrap();
        assert_eq!(rest.entries.len(), 2);
        assert_eq!(rest.next_before, None);
        assert_eq!(
            s.audit_page(Some("task-1"), None, 100)
                .await
                .unwrap()
                .entries
                .len(),
            5
        );

        let update = sqlx::query("UPDATE audit_log SET detail = 'x' WHERE id = 1")
            .execute(&s.pool)
            .await;
        assert!(update.is_err(), "rows cannot be changed");
        let delete = sqlx::query("DELETE FROM audit_log").execute(&s.pool).await;
        assert!(delete.is_err(), "rows cannot be removed");

        // Edited behind the triggers' back: the chain shows it.
        sqlx::query("DROP TRIGGER audit_log_no_update")
            .execute(&s.pool)
            .await
            .unwrap();
        sqlx::query("UPDATE audit_log SET detail = 'call c9' WHERE id = 3")
            .execute(&s.pool)
            .await
            .unwrap();
        assert_eq!(s.verify_audit().await.unwrap(), Some(3));
    }
}
