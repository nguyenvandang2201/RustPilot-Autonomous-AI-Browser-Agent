//! Terminal side of a run: progress lines, approval prompts and `ask_human` answers.

use std::io::{BufRead as _, IsTerminal as _, Write as _};

use async_trait::async_trait;
use rp_agent::EventSink;
use rp_core::{
    ApprovalAnswer, ApprovalRequest, Approver, EventEnvelope, Human, TaskEvent, TaskStatus,
};
use tokio::sync::Mutex;

fn clip(text: &str, max: usize) -> String {
    let one_line = text.split_whitespace().collect::<Vec<_>>().join(" ");
    if one_line.chars().count() > max {
        format!("{}…", one_line.chars().take(max).collect::<String>())
    } else {
        one_line
    }
}

/// Prints a short line per event to stderr.
pub struct Progress {
    pub verbose: bool,
}

impl EventSink for Progress {
    fn emit(&self, e: &EventEnvelope) {
        let line = match &e.event {
            TaskEvent::TaskStarted { spec } => format!("▶ {}", clip(&spec.prompt, 120)),
            TaskEvent::StepStarted { step } => format!("── bước {step}"),
            TaskEvent::Thought { text, .. } if self.verbose => format!("  💭 {}", clip(text, 200)),
            TaskEvent::ActionProposed { name, input, .. } => {
                format!("  → {name} {}", clip(&input.to_string(), 120))
            }
            TaskEvent::ActionExecuted {
                is_error,
                summary,
                duration_ms,
                ..
            } => {
                let mark = if *is_error { "✗" } else { "✓" };
                format!("    {mark} {} ({duration_ms} ms)", clip(summary, 140))
            }
            TaskEvent::ApprovalResolved { approved, .. } => {
                format!(
                    "    {}",
                    if *approved {
                        "được phép"
                    } else {
                        "bị từ chối"
                    }
                )
            }
            TaskEvent::SystemHint { text, .. } => format!("  ⚑ {}", clip(text, 160)),
            TaskEvent::Evaluation { passed, feedback } => {
                if *passed {
                    "  ⚖ judge: đạt".to_owned()
                } else {
                    format!("  ⚖ judge: chưa đạt – {}", clip(feedback, 160))
                }
            }
            TaskEvent::TaskFinished {
                status,
                steps,
                cost_usd,
                ..
            } => {
                let s = match status {
                    TaskStatus::Succeeded => "thành công".to_owned(),
                    TaskStatus::Failed { reason } => format!("thất bại: {reason:?}"),
                    TaskStatus::Running => "đang chạy".to_owned(),
                };
                format!("■ {s} sau {steps} bước, chi phí ≈ ${cost_usd:.4}")
            }
            _ => return,
        };
        eprintln!("{line}");
    }
}

/// Reads one line from stdin without blocking the runtime. `None` when stdin is closed.
async fn read_line() -> Option<String> {
    tokio::task::spawn_blocking(|| {
        let mut s = String::new();
        match std::io::stdin().lock().read_line(&mut s) {
            Ok(0) | Err(_) => None,
            Ok(_) => Some(s.trim().to_owned()),
        }
    })
    .await
    .ok()
    .flatten()
}

/// Asks the person at the terminal. Without a terminal every request is refused.
pub struct TerminalApprover {
    lock: Mutex<()>,
}

impl TerminalApprover {
    pub fn new() -> Self {
        Self {
            lock: Mutex::new(()),
        }
    }
}

#[async_trait]
impl Approver for TerminalApprover {
    async fn approve(&self, req: &ApprovalRequest) -> ApprovalAnswer {
        let _guard = self.lock.lock().await;
        eprintln!();
        eprintln!("⚠ Cần phê duyệt ({:?}): {}", req.risk, req.summary);
        eprintln!("  Lý do: {}", req.reason);
        eprintln!("  Trang: {}", req.page_url);
        if let Some(v) = &req.value {
            eprintln!("  Giá trị sẽ nhập: {v}");
        }
        if !std::io::stdin().is_terminal() {
            eprintln!("  Không có terminal để hỏi: từ chối.");
            return ApprovalAnswer::no();
        }
        if req.value.is_some() {
            eprint!("  Cho phép? [y/N, e = sửa giá trị] ");
        } else {
            eprint!("  Cho phép? [y/N] ");
        }
        let _ = std::io::stderr().flush();
        match read_line().await.as_deref() {
            Some("y" | "Y" | "yes" | "có" | "c") => ApprovalAnswer::yes(),
            Some("e" | "E") if req.value.is_some() => {
                eprint!("  Giá trị mới: ");
                let _ = std::io::stderr().flush();
                let value = read_line().await.unwrap_or_default();
                ApprovalAnswer {
                    approved: true,
                    value: Some(value),
                    note: None,
                }
            }
            _ => {
                eprint!("  Ghi chú cho agent (Enter để bỏ qua): ");
                let _ = std::io::stderr().flush();
                ApprovalAnswer {
                    approved: false,
                    value: None,
                    note: read_line().await.filter(|n| !n.is_empty()),
                }
            }
        }
    }
}

/// Answers `ask_human` from the terminal.
pub struct TerminalHuman {
    lock: Mutex<()>,
}

impl TerminalHuman {
    pub fn new() -> Self {
        Self {
            lock: Mutex::new(()),
        }
    }
}

#[async_trait]
impl Human for TerminalHuman {
    async fn ask(&self, question: &str) -> Option<String> {
        let _guard = self.lock.lock().await;
        if !std::io::stdin().is_terminal() {
            return None;
        }
        eprintln!();
        eprintln!("? RustPilot hỏi: {question}");
        eprint!("  Trả lời (Enter để bỏ qua): ");
        let _ = std::io::stderr().flush();
        read_line().await.filter(|a| !a.is_empty())
    }
}
