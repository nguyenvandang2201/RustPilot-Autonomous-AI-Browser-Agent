//! How many tasks each user may run at once.

use std::collections::HashMap;

/// Per-user limits on running tasks.
#[derive(Debug, Clone, Default)]
pub struct Quotas {
    /// For users without their own limit; `None`: no limit.
    pub default: Option<usize>,
    pub per_user: HashMap<String, usize>,
}

impl Quotas {
    #[must_use]
    pub fn limit_of(&self, user: &str) -> Option<usize> {
        self.per_user.get(user).copied().or(self.default)
    }

    #[must_use]
    pub fn allows(&self, user: &str, running: usize) -> bool {
        self.limit_of(user).is_none_or(|max| running < max)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn users_have_their_own_limit_or_the_default() {
        let q = Quotas {
            default: Some(2),
            per_user: HashMap::from([("admin".to_owned(), 5)]),
        };
        assert!(q.allows("an", 1));
        assert!(!q.allows("an", 2));
        assert!(q.allows("admin", 4));
        assert!(Quotas::default().allows("an", 1000));
    }
}
