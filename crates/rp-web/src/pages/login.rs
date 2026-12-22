use leptos::prelude::*;
use leptos::task::spawn_local;

use crate::{api, auth};

/// Sign in with a local account.
#[component]
pub fn Login() -> impl IntoView {
    let session = auth::session();
    let name = RwSignal::new(String::new());
    let password = RwSignal::new(String::new());
    let error = RwSignal::new(None::<String>);
    let busy = RwSignal::new(false);

    let submit = move |ev: leptos::ev::SubmitEvent| {
        ev.prevent_default();
        busy.set(true);
        let (n, p) = (name.get_untracked(), password.get_untracked());
        spawn_local(async move {
            match api::login(n.trim(), &p).await {
                Ok(me) => {
                    auth::set_csrf(me.csrf_token.clone());
                    password.try_set(String::new());
                    error.try_set(None);
                    session.me.try_set(Some(me));
                }
                Err(e) => {
                    error.try_set(Some(e));
                }
            }
            busy.try_set(false);
        });
    };

    view! {
        <section class="page login">
            <h1>"Sign in"</h1>
            <form on:submit=submit>
                <label class="field">
                    "Name"
                    <input
                        type="text"
                        autocomplete="username"
                        required
                        prop:value=move || name.get()
                        on:input=move |ev| name.set(event_target_value(&ev))
                    />
                </label>
                <label class="field">
                    "Password"
                    <input
                        type="password"
                        autocomplete="current-password"
                        required
                        prop:value=move || password.get()
                        on:input=move |ev| password.set(event_target_value(&ev))
                    />
                </label>
                {move || error.get().map(|e| view! { <p class="error">{e}</p> })}
                <button class="primary" type="submit" disabled=move || busy.get()>
                    "Sign in"
                </button>
            </form>
            <p class="muted">
                "No account yet? An admin creates one with "
                <code>"rustpilot user add <name> --role operator"</code>
                "."
            </p>
        </section>
    }
}
