//! The signed-in user and the session's CSRF token.

use std::cell::RefCell;
use std::rc::Rc;

use leptos::prelude::*;
use rp_protocol::{Me, Role};

thread_local! {
    static CSRF: RefCell<Option<String>> = const { RefCell::new(None) };
    static SIGNED_OUT: RefCell<Option<Rc<dyn Fn()>>> = const { RefCell::new(None) };
}

/// The CSRF token to send with every change.
pub fn csrf() -> Option<String> {
    CSRF.with(|c| c.borrow().clone())
}

pub fn set_csrf(token: Option<String>) {
    CSRF.with(|c| *c.borrow_mut() = token);
}

/// What to do when the server says the session is over.
pub fn on_signed_out(f: Rc<dyn Fn()>) {
    SIGNED_OUT.with(|s| *s.borrow_mut() = Some(f));
}

/// The server answered 401.
pub fn signed_out() {
    set_csrf(None);
    let f = SIGNED_OUT.with(|s| s.borrow().clone());
    if let Some(f) = f {
        f();
    }
}

/// The user, shared by every page.
#[derive(Clone, Copy)]
pub struct Session {
    pub me: RwSignal<Option<Me>>,
}

impl Session {
    /// Whether the user may do what `role` may.
    pub fn can(&self, role: Role) -> bool {
        self.me
            .with(|m| m.as_ref().is_some_and(|m| m.role.allows(role)))
    }
}

pub fn session() -> Session {
    use_context::<Session>().unwrap_or(Session {
        me: RwSignal::new(None),
    })
}
