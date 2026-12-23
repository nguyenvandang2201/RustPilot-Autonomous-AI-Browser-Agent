//! The state of a session, so a task can go on in another browser (another worker): the
//! open tabs, the cookies and the `localStorage` of the pages' origins.
//!
//! A snapshot holds credentials (session cookies). It is kept only with the task's
//! checkpoint, which the coordinator encrypts at rest when a key is configured.

use chromey::cdp::browser_protocol::network::CookieParam;
use chromey::cdp::browser_protocol::storage::{GetCookiesParams, SetCookiesParams};
use chromey::cdp::js_protocol::runtime::EvaluateParams;
use serde::{Deserialize, Serialize};
use serde_json::Value;

use super::{Exec, Session, bounded};
use crate::wait;

/// Reads the active page's origin and its `localStorage` as JSON.
const READ_STORAGE: &str = "(() => { try { return JSON.stringify({ origin: location.origin, \
     items: Object.entries(localStorage) }); } catch (e) { return null; } })()";

/// The `localStorage` of one origin.
#[derive(Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct OriginStorage {
    pub origin: String,
    pub items: Vec<(String, String)>,
}

/// Tabs, cookies and storage of a session.
#[derive(Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct SessionSnapshot {
    /// The URL of every tab, in order.
    pub tabs: Vec<String>,
    pub active: Option<usize>,
    /// CDP `Network.Cookie` objects.
    pub cookies: Vec<Value>,
    pub local_storage: Vec<OriginStorage>,
}

impl std::fmt::Debug for SessionSnapshot {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        // Cookie and storage values can be credentials.
        f.debug_struct("SessionSnapshot")
            .field("tabs", &self.tabs)
            .field("active", &self.active)
            .field("cookies", &self.cookies.len())
            .field(
                "local_storage",
                &self
                    .local_storage
                    .iter()
                    .map(|o| (&o.origin, o.items.len()))
                    .collect::<Vec<_>>(),
            )
            .finish()
    }
}

fn is_web(url: &str) -> bool {
    url.starts_with("https://") || url.starts_with("http://")
}

/// A cookie as read back to one that can be set. A session cookie has no expiry.
fn cookie_param(c: &Value) -> Option<CookieParam> {
    let mut c = c.clone();
    let o = c.as_object_mut()?;
    if o.get("session").and_then(Value::as_bool) == Some(true) {
        o.remove("expires");
    }
    serde_json::from_value(c).ok()
}

impl Session {
    /// The tabs, cookies and `localStorage` of this session.
    pub async fn export_state(&self) -> Exec<SessionSnapshot> {
        let mut snap = SessionSnapshot {
            active: self.active,
            ..SessionSnapshot::default()
        };
        for t in &self.tabs {
            let url = t.page.url().await.ok().flatten().unwrap_or_default();
            if is_web(&url)
                && let Ok(r) = t
                    .page
                    .evaluate_expression(EvaluateParams::new(READ_STORAGE))
                    .await
                && let Ok(Some(json)) = r.into_value::<Option<String>>()
                && let Ok(storage) = serde_json::from_str::<OriginStorage>(&json)
                && !storage.items.is_empty()
                && !snap
                    .local_storage
                    .iter()
                    .any(|o| o.origin == storage.origin)
            {
                snap.local_storage.push(storage);
            }
            snap.tabs.push(url);
        }
        let params = GetCookiesParams {
            browser_context_id: Some(self.context.clone()),
        };
        let cookies = {
            let b = self.browser.lock().await;
            bounded(b.execute(params)).await?.result.cookies
        };
        snap.cookies = cookies
            .iter()
            .filter_map(|c| serde_json::to_value(c).ok())
            .collect();
        Ok(snap)
    }

    /// Opens the tabs of a snapshot with its cookies and storage, in this (new) session.
    /// Element references from before are gone: the agent reads the pages again.
    pub async fn restore_state(&mut self, snap: &SessionSnapshot) -> Exec<()> {
        let cookies: Vec<CookieParam> = snap.cookies.iter().filter_map(cookie_param).collect();
        if !cookies.is_empty() {
            let mut params = SetCookiesParams::new(cookies);
            params.browser_context_id = Some(self.context.clone());
            let b = self.browser.lock().await;
            bounded(b.execute(params)).await?;
        }
        let mut stored: Vec<&OriginStorage> = snap.local_storage.iter().collect();
        for (i, url) in snap.tabs.iter().enumerate() {
            if i >= self.tabs.len() {
                self.open_tab("about:blank").await?;
            }
            let ti = i.min(self.tabs.len() - 1);
            if !is_web(url) {
                continue;
            }
            if let Err(e) = self.navigate(ti, url).await {
                // The page may be gone; the other tabs and the cookies still help.
                tracing::warn!(error = %e, "a tab of the snapshot did not load");
                continue;
            }
            wait::settle(&self.tabs[ti], 0, &self.alive).await;
            // The storage of this tab's origin, once: set it and load the page again so the
            // page's scripts see it.
            let origin = self.tabs[ti]
                .page
                .evaluate_expression(EvaluateParams::new("location.origin"))
                .await
                .ok()
                .and_then(|r| r.into_value::<String>().ok())
                .unwrap_or_default();
            if let Some(pos) = stored.iter().position(|o| o.origin == origin) {
                let storage = stored.remove(pos);
                let items = serde_json::to_string(&storage.items).unwrap_or_default();
                let literal = serde_json::to_string(&items).unwrap_or_default();
                let script = format!(
                    "(() => {{ for (const [k, v] of JSON.parse({literal})) localStorage.setItem(k, v); }})()"
                );
                self.tabs[ti]
                    .page
                    .evaluate_expression(EvaluateParams::new(script))
                    .await?;
                self.navigate(ti, "reload").await?;
                wait::settle(&self.tabs[ti], 0, &self.alive).await;
            }
        }
        if let Some(a) = snap.active.filter(|a| *a < self.tabs.len()) {
            self.active = Some(a);
        }
        self.after_takeover();
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used, clippy::expect_used)]

    use serde_json::json;

    use super::*;

    #[test]
    fn cookies_read_back_can_be_set() {
        let session = json!({
            "name": "sid", "value": "s3cret", "domain": "shop.test", "path": "/",
            "expires": -1, "size": 9, "httpOnly": true, "secure": false, "session": true,
            "priority": "Medium", "sameParty": false, "sourceScheme": "NonSecure", "sourcePort": 80
        });
        let p = cookie_param(&session).unwrap();
        assert_eq!((p.name.as_str(), p.value.as_str()), ("sid", "s3cret"));
        assert_eq!(p.domain.as_deref(), Some("shop.test"));
        assert!(p.expires.is_none(), "a session cookie has no expiry");
        assert_eq!(p.http_only, Some(true));

        let lasting = json!({ "name": "pref", "value": "vi", "domain": ".shop.test",
            "path": "/", "expires": 1_900_000_000.0, "session": false });
        assert!(cookie_param(&lasting).unwrap().expires.is_some());
    }

    #[test]
    fn debug_does_not_show_values() {
        let s = SessionSnapshot {
            tabs: vec!["https://shop.test/".into()],
            active: Some(0),
            cookies: vec![json!({ "name": "sid", "value": "s3cret" })],
            local_storage: vec![OriginStorage {
                origin: "https://shop.test".into(),
                items: vec![("token".into(), "t0ken".into())],
            }],
        };
        let d = format!("{s:?}");
        assert!(!d.contains("s3cret") && !d.contains("t0ken"), "{d}");
        let back: SessionSnapshot =
            serde_json::from_value(serde_json::to_value(&s).unwrap()).unwrap();
        assert_eq!(back, s);
    }
}
