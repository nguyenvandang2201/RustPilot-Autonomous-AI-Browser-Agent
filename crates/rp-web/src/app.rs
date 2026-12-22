//! The page frame, sign-in and the routes.

use std::rc::Rc;

use leptos::prelude::*;
use leptos::task::spawn_local;
use leptos_router::components::{Route, Router, Routes};
use leptos_router::path;

use crate::api;
use crate::auth::{self, Session};
use crate::pages::{Approvals, Dashboard, History, Login, NewTask, TaskPage};

#[component]
pub fn App() -> impl IntoView {
    let session = Session {
        me: RwSignal::new(None),
    };
    provide_context(session);
    let checked = RwSignal::new(false);
    let error = RwSignal::new(None::<String>);
    auth::on_signed_out(Rc::new(move || {
        session.me.try_set(None);
    }));
    spawn_local(async move {
        match api::me().await {
            Ok(me) => {
                auth::set_csrf(me.as_ref().and_then(|m| m.csrf_token.clone()));
                session.me.try_set(me);
            }
            Err(e) => {
                error.try_set(Some(e));
            }
        }
        checked.try_set(true);
    });
    let sign_out = move |_| {
        spawn_local(async move {
            let _ = api::logout().await;
            auth::set_csrf(None);
            session.me.try_set(None);
        });
    };
    let signed_in = move || session.me.with(Option::is_some);

    view! {
        <Router>
            <header class="top">
                <a class="brand" href="/">"RustPilot"</a>
                <Show when=signed_in>
                    <nav>
                        <a href="/">"Dashboard"</a>
                        <a href="/new">"New task"</a>
                        <a href="/approvals">"Approvals"</a>
                        <a href="/history">"History"</a>
                        <a href="/api/docs" target="_blank" rel="noopener">"API"</a>
                    </nav>
                    <span class="who">
                        {move || {
                            session
                                .me
                                .with(|m| {
                                    m.as_ref()
                                        .map(|m| format!("{} ({})", m.username, m.role.as_str()))
                                })
                        }}
                        <button class="link" on:click=sign_out>"Sign out"</button>
                    </span>
                </Show>
            </header>
            <main>
                {move || error.get().map(|e| view! { <p class="error">{e}</p> })}
                <Show
                    when=move || checked.get()
                    fallback=|| view! { <p class="empty">"Loading…"</p> }
                >
                    <Show when=signed_in fallback=|| view! { <Login /> }>
                        <Routes fallback=|| view! { <p class="empty">"There is no such page."</p> }>
                            <Route path=path!("/") view=Dashboard />
                            <Route path=path!("/new") view=NewTask />
                            <Route path=path!("/approvals") view=Approvals />
                            <Route path=path!("/history") view=History />
                            <Route path=path!("/tasks/:id") view=TaskPage />
                        </Routes>
                    </Show>
                </Show>
            </main>
        </Router>
    }
}
