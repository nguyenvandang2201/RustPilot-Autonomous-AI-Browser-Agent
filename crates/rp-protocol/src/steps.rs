//! Steps from events. The server stores the result; the web UI runs the same code on the
//! events it receives live.

use rp_core::{EventEnvelope, TaskEvent};

use crate::api::{ActionView, StepView};

fn step_mut(steps: &mut Vec<StepView>, step: u32, ts_ms: u64) -> &mut StepView {
    let i = match steps.iter().position(|s| s.step == step) {
        Some(i) => i,
        None => {
            steps.push(StepView {
                step,
                started_ms: ts_ms,
                ..StepView::default()
            });
            steps.sort_by_key(|s| s.step);
            steps.iter().position(|s| s.step == step).unwrap_or(0)
        }
    };
    &mut steps[i]
}

fn action_mut<'a>(step: &'a mut StepView, call_id: &str) -> Option<&'a mut ActionView> {
    step.actions.iter_mut().find(|a| a.call_id == call_id)
}

/// Folds one event into the steps of its task and returns the step it changed, if any.
pub fn apply_event(steps: &mut Vec<StepView>, env: &EventEnvelope) -> Option<u32> {
    let ts = env.ts_ms;
    match &env.event {
        TaskEvent::StepStarted { step } => {
            let s = step_mut(steps, *step, ts);
            s.started_ms = ts;
            Some(*step)
        }
        TaskEvent::Thought { step, text } => {
            step_mut(steps, *step, ts).thoughts.push(text.clone());
            Some(*step)
        }
        TaskEvent::ActionProposed {
            step,
            call_id,
            name,
            input,
        } => {
            let s = step_mut(steps, *step, ts);
            match action_mut(s, call_id) {
                Some(a) => {
                    a.name.clone_from(name);
                    a.input = input.clone();
                }
                None => s.actions.push(ActionView {
                    call_id: call_id.clone(),
                    name: name.clone(),
                    input: input.clone(),
                    is_error: None,
                    summary: None,
                    duration_ms: None,
                    approved: None,
                }),
            }
            Some(*step)
        }
        TaskEvent::ApprovalResolved {
            step,
            call_id,
            approved,
            edited,
            note,
        } => {
            let s = step_mut(steps, *step, ts);
            if let Some(a) = action_mut(s, call_id) {
                a.approved = Some(*approved);
            }
            if *edited {
                s.notes
                    .push("The user changed the value before approving.".into());
            }
            if let Some(n) = note {
                s.notes.push(format!("Note from the user: {n}"));
            }
            Some(*step)
        }
        TaskEvent::InjectionSuspected { step, url, reason } => {
            step_mut(steps, *step, ts)
                .notes
                .push(format!("Possible prompt injection on {url}: {reason}"));
            Some(*step)
        }
        TaskEvent::Takeover { step, active } => {
            step_mut(steps, *step, ts).notes.push(
                if *active {
                    "The user took over the browser."
                } else {
                    "The user handed the browser back."
                }
                .into(),
            );
            Some(*step)
        }
        TaskEvent::ActionExecuted {
            step,
            call_id,
            is_error,
            summary,
            duration_ms,
        } => {
            let s = step_mut(steps, *step, ts);
            if let Some(a) = action_mut(s, call_id) {
                a.is_error = Some(*is_error);
                a.summary = Some(summary.clone());
                a.duration_ms = Some(*duration_ms);
            }
            Some(*step)
        }
        TaskEvent::Observation {
            step,
            url,
            title,
            screenshot,
        } => {
            let s = step_mut(steps, *step, ts);
            s.url = Some(url.clone());
            s.title = Some(title.clone());
            s.screenshot = screenshot.is_some();
            s.duration_ms = Some(ts.saturating_sub(s.started_ms));
            Some(*step)
        }
        TaskEvent::LlmUsage {
            step,
            input,
            cache_read,
            cache_write,
            output,
            cost_usd,
        } => {
            let s = step_mut(steps, *step, ts);
            s.tokens_in += input + cache_read + cache_write;
            s.tokens_out += output;
            s.cost_usd += cost_usd;
            Some(*step)
        }
        TaskEvent::SystemHint { step, text } => {
            step_mut(steps, *step, ts).notes.push(text.clone());
            Some(*step)
        }
        TaskEvent::PlanUpdated { step, plan } => {
            step_mut(steps, *step, ts)
                .notes
                .push(format!("Plan:\n{}", plan.render()));
            Some(*step)
        }
        TaskEvent::TaskStarted { .. }
        | TaskEvent::ApprovalRequested { .. }
        | TaskEvent::Paused { .. }
        | TaskEvent::Resumed { .. }
        | TaskEvent::Evaluation { .. }
        | TaskEvent::TaskFinished { .. } => None,
    }
}

#[cfg(test)]
mod tests {
    use rp_core::{RiskLevel, TaskId};
    use serde_json::json;

    use super::*;

    fn env(seq: u64, event: TaskEvent) -> EventEnvelope {
        EventEnvelope {
            task_id: TaskId::new(),
            seq,
            ts_ms: 1_000 + seq * 10,
            event,
        }
    }

    #[test]
    fn a_step_collects_its_events() {
        let events = [
            TaskEvent::StepStarted { step: 1 },
            TaskEvent::LlmUsage {
                step: 1,
                input: 100,
                cache_read: 50,
                cache_write: 0,
                output: 20,
                cost_usd: 0.01,
            },
            TaskEvent::Thought {
                step: 1,
                text: "Open the cart.".into(),
            },
            TaskEvent::ActionProposed {
                step: 1,
                call_id: "c1".into(),
                name: "left_click".into(),
                input: json!({"target": {"type": "ref", "ref": "ref_2"}}),
            },
            TaskEvent::ApprovalRequested {
                step: 1,
                call_id: "c1".into(),
                reason: "order".into(),
                risk: RiskLevel::High,
            },
            TaskEvent::ApprovalResolved {
                step: 1,
                call_id: "c1".into(),
                approved: true,
                edited: false,
                note: None,
            },
            TaskEvent::ActionExecuted {
                step: 1,
                call_id: "c1".into(),
                is_error: false,
                summary: "Clicked.".into(),
                duration_ms: 40,
            },
            TaskEvent::Observation {
                step: 1,
                url: "https://shop.test/cart".into(),
                title: "Cart".into(),
                screenshot: Some("screenshots/step_001.jpg".into()),
            },
            TaskEvent::StepStarted { step: 2 },
        ];
        let mut steps = Vec::new();
        for (i, e) in events.into_iter().enumerate() {
            apply_event(&mut steps, &env(i as u64 + 1, e));
        }
        assert_eq!(steps.len(), 2);
        let s = &steps[0];
        assert_eq!(s.thoughts, ["Open the cart."]);
        assert_eq!(s.tokens_in, 150);
        assert!(s.screenshot);
        assert_eq!(s.duration_ms, Some(70));
        let a = &s.actions[0];
        assert_eq!(
            (a.approved, a.is_error, a.duration_ms),
            (Some(true), Some(false), Some(40))
        );
    }

    #[test]
    fn steps_stay_in_order_whatever_arrives_first() {
        let mut steps = Vec::new();
        apply_event(&mut steps, &env(2, TaskEvent::StepStarted { step: 2 }));
        apply_event(&mut steps, &env(1, TaskEvent::StepStarted { step: 1 }));
        assert_eq!(steps.iter().map(|s| s.step).collect::<Vec<_>>(), [1, 2]);
    }
}
