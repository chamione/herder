//! Signing in: the welcome page a browser with no machine opens on, and the form that adds a
//! machine or hub from what the person pastes, then signs in to it with a passkey or a code,
//! claims it, or joins it with an invite.

use herder_client_core::FleetMachine;
use herder_protocol::{PersonInfo, Timestamp};
use leptos::prelude::*;
use leptos::task::spawn_local;

use crate::app::Ctx;
use crate::paste::{self, InviteLink, Pasted};
use crate::sign_in;

/// Where signing in stands.
#[derive(Clone, Debug, PartialEq)]
enum Step {
    /// Waiting for the person.
    Ready,
    /// Signing in; what it is doing.
    Working(&'static str),
    /// A login code, waiting for another device of the person to approve it.
    Code { code: String, expires: Timestamp },
    /// It failed, and why.
    Failed(String),
}

/// The page a browser with no machine opens on: what herder is here, and the form to sign in.
// screen: welcome
#[component]
pub fn Welcome(ctx: Ctx, demo: Callback<()>) -> impl IntoView {
    view! {
        <main class="welcome">
            <div class="welcome-card">
                <div class="brand">
                    <span class="brand-mark" aria-hidden="true"></span>
                    "herder"
                </div>
                <h1>"Sign in to your machines"</h1>
                <p class="lead">
                    "This browser becomes one of your devices. Paste a herder link from another \
                     device, or a machine's wss:// address."
                </p>
                <AddMachine ctx=ctx done=Callback::new(|()| ()) />
                <p class="footnote">
                    "Its keys stay in this browser. Each machine lists it under your devices, \
                     where you can sign it out."
                </p>
                <p class="footnote">
                    "No machine yet? "
                    <button class="link" data-action="explore-demo" on:click=move |_| demo.run(())>
                        "Explore the demo"
                    </button>
                </p>
            </div>
        </main>
    }
}

/// The form that adds a machine or hub: paste its link or address, then sign in, claim it or
/// join it, as what was pasted allows. `done` runs once it is added. A fleet link signs in to
/// each of its machines (`join-fleet`).
// screen: add-machine
// screen: join-fleet
#[component]
pub fn AddMachine(ctx: Ctx, done: Callback<()>) -> impl IntoView {
    let text = RwSignal::new(String::new());
    let fingerprint = RwSignal::new(String::new());
    let claiming = RwSignal::new(false);
    let step = RwSignal::new(Step::Ready);
    let pasted = Memo::new(move |_| text.with(|text| paste::read(text)));

    // Runs `action` unless another runs, showing `doing` meanwhile.
    let run =
        move |doing: &'static str,
              action: std::pin::Pin<Box<dyn Future<Output = Result<(), String>>>>| {
            if matches!(step.get_untracked(), Step::Working(_) | Step::Code { .. }) {
                return;
            }
            step.set(Step::Working(doing));
            spawn_local(async move {
                match action.await {
                    Ok(()) => {
                        step.set(Step::Ready);
                        text.set(String::new());
                        // Signed in, the app may already have left this page.
                        done.try_run(());
                    }
                    Err(err) => step.set(Step::Failed(err)),
                }
            });
        };

    let targets = move || {
        pasted
            .get()
            .and_then(|pasted| pasted.sign_in_targets(&fingerprint.get()))
    };
    let passkey_ctx = ctx.clone();
    let with_passkey = move |_| {
        let Ok(pasted) = pasted.get() else { return };
        match targets() {
            Ok(targets) => {
                let ctx = passkey_ctx.clone();
                run(
                    "Signing in…",
                    Box::pin(async move {
                        sign_in::with_passkey(&ctx, targets, pasted.passkeys()).await
                    }),
                );
            }
            Err(err) => step.set(Step::Failed(err)),
        }
    };
    let code_ctx = ctx.clone();
    let with_code = move |_| match targets() {
        Ok(targets) => {
            let Some(target) = targets.into_iter().next() else {
                return;
            };
            let ctx = code_ctx.clone();
            run(
                "Asking for a code…",
                Box::pin(async move {
                    sign_in::with_code(&ctx, target, move |code, expires| {
                        step.set(Step::Code { code, expires })
                    })
                    .await
                }),
            );
        }
        Err(err) => step.set(Step::Failed(err)),
    };

    let error = move || match (text.with(|text| text.trim().is_empty()), pasted.get()) {
        (false, Err(err)) => Some(view! { <p class="error">{err}</p> }),
        _ => None,
    };
    let kind = move || pasted.get().ok();
    let claim_ctx = ctx.clone();
    let invite_ctx = ctx.clone();
    let actions = move || {
        let pasted = kind()?;
        let view = match pasted {
            Pasted::Own(own) => {
                let target = FleetMachine::at(own.hosts.clone(), own.fingerprint.clone());
                view! {
                    <Claim
                        ctx=claim_ctx.clone()
                        target=target
                        code=own.code.clone()
                        machine=own.name.clone()
                        done=done
                    />
                }
                .into_any()
            }
            Pasted::Invite(invite) => {
                view! { <JoinInvite ctx=invite_ctx.clone() invite=invite done=done /> }.into_any()
            }
            Pasted::Address(_) if claiming.get() => match targets() {
                Ok(targets) => view! {
                    <Claim
                        ctx=claim_ctx.clone()
                        target=targets[0].clone()
                        code=String::new()
                        machine=None
                        done=done
                    />
                }
                .into_any(),
                Err(err) => view! { <p class="error">{err}</p> }.into_any(),
            },
            Pasted::Address(_) | Pasted::Fleet(_) | Pasted::Login(_) => {
                let address = matches!(pasted, Pasted::Address(_));
                view! {
                    <div class="actions">
                        <button class="primary" data-action="passkey" on:click=with_passkey.clone()>
                            "Sign in with a passkey"
                        </button>
                        <button class="secondary" data-action="code" on:click=with_code.clone()>
                            "Sign in with a code"
                        </button>
                    </div>
                    <Show when=move || address>
                        <button class="link" data-action="claim" on:click=move |_| claiming.set(true)>
                            "A fresh machine? Claim it with its code"
                        </button>
                    </Show>
                }
                .into_any()
            }
        };
        Some(view)
    };

    view! {
        <form class="add-machine" on:submit=|ev| ev.prevent_default()>
            <label for="paste">"Link or address"</label>
            <textarea
                id="paste"
                name="paste"
                rows="3"
                spellcheck="false"
                autocomplete="off"
                placeholder="herder://… or wss://…"
                prop:value=move || text.get()
                on:input=move |ev| {
                    text.set(event_target_value(&ev));
                    claiming.set(false);
                    step.set(Step::Ready);
                }
            ></textarea>
            {error}
            <Show when=move || kind().is_some_and(|pasted| pasted.needs_fingerprint())>
                <label for="fingerprint">"Fingerprint"</label>
                <input
                    id="fingerprint"
                    name="fingerprint"
                    class="mono"
                    spellcheck="false"
                    autocomplete="off"
                    placeholder="64 hex digits, from herder status"
                    prop:value=move || fingerprint.get()
                    on:input=move |ev| fingerprint.set(event_target_value(&ev))
                />
            </Show>
            {actions}
            <StepView step=step />
        </form>
    }
}

/// Claims a fresh daemon at `target` as its first owner, with its claim `code` (as the
/// `herder://own` link carries it, or typed): with the passkey the person's machines know them
/// by when this browser is on one, else with a new passkey for their name.
// screen: claim
#[component]
fn Claim(
    ctx: Ctx,
    target: FleetMachine,
    code: String,
    machine: Option<String>,
    done: Callback<()>,
) -> impl IntoView {
    let code = RwSignal::new(code);
    let name = RwSignal::new(String::new());
    let step = RwSignal::new(Step::Ready);
    let (me, fresh) = known_me(&ctx);
    let claim = move |_| {
        let me = me
            .get_untracked()
            .flatten()
            .filter(|_| !fresh.get_untracked());
        let (code, name) = (code.get().trim().to_owned(), name.get().trim().to_owned());
        if code.is_empty() || (name.is_empty() && me.is_none()) {
            step.set(Step::Failed(
                "Give the claim code and your name.".to_owned(),
            ));
            return;
        }
        if matches!(step.get_untracked(), Step::Working(_)) {
            return;
        }
        step.set(Step::Working("Claiming…"));
        let (ctx, target) = (ctx.clone(), target.clone());
        spawn_local(async move {
            match sign_in::claim(&ctx, target, code, name, me).await {
                Ok(()) => {
                    step.set(Step::Ready);
                    // Signed in, the app may already have left this page.
                    done.try_run(());
                }
                Err(err) => step.set(Step::Failed(err)),
            }
        });
    };
    let title = match machine {
        Some(machine) => format!("Claim {machine}"),
        None => "Claim this machine".to_owned(),
    };
    let reusing = move || me.get().flatten().is_some() && !fresh.get();
    view! {
        <section class="sub-form">
            <h2>{title}</h2>
            <p class="secondary-text">
                {move || match me.get().flatten().filter(|_| !fresh.get()) {
                    Some(me) => format!(
                        "You become its owner as {}, with the passkey your machines know you by. \
                         The code is the one its terminal shows.",
                        me.name
                    ),
                    None => "You become its owner, with a new passkey. The code is the one its \
                             terminal shows."
                        .to_owned(),
                }}
            </p>
            <label for="claim-code">"Claim code"</label>
            <input
                id="claim-code"
                class="mono"
                autocomplete="off"
                prop:value=move || code.get()
                on:input=move |ev| code.set(event_target_value(&ev))
            />
            <Show when=move || !reusing()>
                <label for="claim-name">"Your name"</label>
                <input
                    id="claim-name"
                    autocomplete="name"
                    prop:value=move || name.get()
                    on:input=move |ev| name.set(event_target_value(&ev))
                />
            </Show>
            <div class="actions">
                <button class="primary" data-action="claim-now" on:click=claim>
                    {move || if reusing() { "Claim with your passkey" } else { "Claim with a new passkey" }}
                </button>
            </div>
            <PasskeyChoice me=me fresh=fresh />
            <StepView step=step />
        </section>
    }
}

/// You as this browser's machines know you, once asked (`None` until then), and whether the
/// person chose a new passkey over it.
fn known_me(ctx: &Ctx) -> (RwSignal<Option<Option<PersonInfo>>>, RwSignal<bool>) {
    let me = RwSignal::new(None);
    let fresh = RwSignal::new(false);
    let ctx = ctx.clone();
    spawn_local(async move {
        let known = sign_in::known_me(&ctx).await;
        me.try_set(Some(known));
    });
    (me, fresh)
}

/// The other way, for someone whose machines know them: a new passkey, or back to theirs.
#[component]
fn PasskeyChoice(me: RwSignal<Option<Option<PersonInfo>>>, fresh: RwSignal<bool>) -> impl IntoView {
    move || {
        me.get().flatten().map(|_| {
            view! {
                <button class="link" data-action="other-passkey" on:click=move |_| fresh.update(|f| *f = !*f)>
                    {move || if fresh.get() { "Use the passkey you have" } else { "Use a new passkey instead" }}
                </button>
            }
        })
    }
}

/// Joins the machines of a `herder://invite` link: with the passkey the person's machines
/// know them by when this browser is on one, else as their name with a new passkey.
// screen: join-invite
#[component]
fn JoinInvite(ctx: Ctx, invite: InviteLink, done: Callback<()>) -> impl IntoView {
    let name = RwSignal::new(String::new());
    let step = RwSignal::new(Step::Ready);
    let (me, fresh) = known_me(&ctx);
    let names: Vec<String> = invite
        .machines
        .iter()
        .map(|machine| {
            machine
                .name
                .clone()
                .unwrap_or_else(|| "a machine".to_owned())
        })
        .collect();
    let role = if invite.owner { "an owner" } else { "a member" };
    let by = invite.by.clone().unwrap_or_else(|| "Someone".to_owned());
    let summary = format!("{by} invited you to {} as {role}.", names.join(", "));
    let join = move |_| {
        let me = me
            .get_untracked()
            .flatten()
            .filter(|_| !fresh.get_untracked());
        let name = name.get().trim().to_owned();
        if name.is_empty() && me.is_none() {
            step.set(Step::Failed(
                "Give your name, as others will see it.".to_owned(),
            ));
            return;
        }
        if matches!(step.get_untracked(), Step::Working(_)) {
            return;
        }
        step.set(Step::Working("Joining…"));
        let (ctx, invite) = (ctx.clone(), invite.clone());
        spawn_local(async move {
            match sign_in::join(&ctx, invite, name, me).await {
                Ok(()) => {
                    step.set(Step::Ready);
                    // Signed in, the app may already have left this page.
                    done.try_run(());
                }
                Err(err) => step.set(Step::Failed(err)),
            }
        });
    };
    let reusing = move || me.get().flatten().is_some() && !fresh.get();
    view! {
        <section class="sub-form">
            <h2>"Accept the invite"</h2>
            <p class="secondary-text">{summary}</p>
            <Show
                when=move || !reusing()
                fallback=move || {
                    view! {
                        <p class="secondary-text">
                            {move || me.get().flatten().map(|me| format!(
                                "You join as {}, with the passkey your machines know you by.",
                                me.name
                            ))}
                        </p>
                    }
                }
            >
                <label for="join-name">"Your name"</label>
                <input
                    id="join-name"
                    autocomplete="name"
                    prop:value=move || name.get()
                    on:input=move |ev| name.set(event_target_value(&ev))
                />
            </Show>
            <div class="actions">
                <button class="primary" data-action="join" on:click=join>
                    {move || if reusing() { "Join with your passkey" } else { "Join with a new passkey" }}
                </button>
            </div>
            <PasskeyChoice me=me fresh=fresh />
            <StepView step=step />
        </section>
    }
}

/// Where signing in stands, under the form.
#[component]
fn StepView(step: RwSignal<Step>) -> impl IntoView {
    move || match step.get() {
        Step::Ready => None,
        Step::Working(doing) => Some(
            view! {
                <p class="status" role="status">
                    <span class="spinner" aria-hidden="true"></span>
                    {doing}
                </p>
            }
            .into_any(),
        ),
        Step::Code { code, expires } => {
            let minutes = expires.duration_since(Timestamp::now()).as_secs().max(0) / 60 + 1;
            Some(
                view! {
                    <div class="login-code" role="status">
                        <p>"Approve this code in herder on a device you're signed in on:"</p>
                        <p class="code">{code}</p>
                        <p class="secondary-text">{format!("It expires in {minutes} min.")}</p>
                    </div>
                }
                .into_any(),
            )
        }
        Step::Failed(err) => Some(view! { <p class="error" role="alert">{err}</p> }.into_any()),
    }
}
