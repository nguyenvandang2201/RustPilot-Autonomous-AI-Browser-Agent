//! The page frame and the routes.

use leptos::prelude::*;
use leptos_router::components::{Route, Router, Routes};
use leptos_router::path;

use crate::pages::{Dashboard, History, NewTask, TaskPage};

#[component]
pub fn App() -> impl IntoView {
    view! {
        <Router>
            <header class="top">
                <a class="brand" href="/">"RustPilot"</a>
                <nav>
                    <a href="/">"Dashboard"</a>
                    <a href="/new">"New task"</a>
                    <a href="/history">"History"</a>
                    <a href="/api/docs" target="_blank" rel="noopener">"API"</a>
                </nav>
            </header>
            <main>
                <Routes fallback=|| view! { <p class="empty">"There is no such page."</p> }>
                    <Route path=path!("/") view=Dashboard />
                    <Route path=path!("/new") view=NewTask />
                    <Route path=path!("/history") view=History />
                    <Route path=path!("/tasks/:id") view=TaskPage />
                </Routes>
            </main>
        </Router>
    }
}
