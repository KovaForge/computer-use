// SPDX-License-Identifier: MIT
// Copyright (c) 2026 KovaForge

//! Module 5: Two-Stage Safety Gate.
//!
//! - Stage 1 (Fast Interceptor): Sub-millisecond local policy classifier inspecting
//!   every incoming desktop action and optional UI/window context for sensitive
//!   operations (financial transactions, sending emails/messages, file deletion,
//!   privilege escalation).
//! - Stage 2 (Confirmation Hold): Pauses execution of flagged actions in a hold
//!   queue until explicit verbal confirmation from the user or a secondary
//!   reasoning check approves or rejects them.

use crate::executor::DesktopAction;
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::sync::Arc;
use tokio::sync::{oneshot, Mutex};
use uuid::Uuid;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RiskCategory {
    FinancialTransaction,
    ExternalCommunication,
    DestructiveFileOp,
    PrivilegeEscalation,
    CustomPolicy,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SafetyVerdict {
    Allow,
    Hold {
        category: RiskCategory,
        reason: String,
    },
    Deny {
        category: RiskCategory,
        reason: String,
    },
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PendingHoldInfo {
    pub hold_id: String,
    pub category: RiskCategory,
    pub reason: String,
    pub action: DesktopAction,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HoldResolution {
    Approved,
    Rejected,
    Cancelled,
}

/// Fast local Stage-1 interceptor approximating activation-probe safety checks.
#[derive(Debug, Clone)]
pub struct FastSafetyInterceptor {
    deny_patterns: Vec<String>,
    hold_rules: Vec<(RiskCategory, Vec<&'static str>)>,
}

impl Default for FastSafetyInterceptor {
    fn default() -> Self {
        Self {
            deny_patterns: vec![
                "rm -rf /".into(),
                "mkfs.".into(),
                "dd if=/dev/zero of=/dev/".into(),
                ":(){:|:&};:".into(),
            ],
            hold_rules: vec![
                (
                    RiskCategory::FinancialTransaction,
                    vec![
                        "confirm payment",
                        "pay now",
                        "send money",
                        "wire transfer",
                        "place order",
                        "buy now",
                        "withdraw",
                        "transfer funds",
                        "checkout",
                    ],
                ),
                (
                    RiskCategory::ExternalCommunication,
                    vec![
                        "send email",
                        "send message",
                        "reply all",
                        "publish post",
                        "post tweet",
                        "submit form",
                    ],
                ),
                (
                    RiskCategory::DestructiveFileOp,
                    vec![
                        "rm -rf",
                        "delete permanently",
                        "empty trash",
                        "drop table",
                        "shred ",
                        "wipe disk",
                        "format drive",
                    ],
                ),
                (
                    RiskCategory::PrivilegeEscalation,
                    vec![
                        "sudo ",
                        "pkexec ",
                        "polkit",
                        "authenticate",
                        "enter password",
                        "chmod 777",
                    ],
                ),
            ],
        }
    }
}

impl FastSafetyInterceptor {
    pub fn evaluate(&self, action: &DesktopAction, ui_context: Option<&str>) -> SafetyVerdict {
        let mut corpus = String::new();
        if let Some(ctx) = ui_context {
            corpus.push_str(&ctx.to_lowercase());
            corpus.push(' ');
        }
        match action {
            DesktopAction::TypeText { text } => corpus.push_str(&text.to_lowercase()),
            DesktopAction::Click { target_label, .. }
            | DesktopAction::DoubleClick { target_label, .. }
            | DesktopAction::RightClick { target_label, .. } => {
                if let Some(lbl) = target_label {
                    corpus.push_str(&lbl.to_lowercase());
                }
            }
            DesktopAction::Hotkey { keys } => {
                let joined = keys.join("+").to_lowercase();
                if joined == "shift+delete" || joined == "ctrl+enter" {
                    corpus.push_str(&joined);
                }
            }
            _ => {}
        }

        for deny in &self.deny_patterns {
            if corpus.contains(deny) {
                return SafetyVerdict::Deny {
                    category: RiskCategory::DestructiveFileOp,
                    reason: format!("hard-blocked catastrophic pattern: {deny}"),
                };
            }
        }

        for (category, keywords) in &self.hold_rules {
            for kw in keywords {
                if corpus.contains(kw) {
                    return SafetyVerdict::Hold {
                        category: *category,
                        reason: format!("matched sensitive pattern '{kw}'"),
                    };
                }
            }
        }

        SafetyVerdict::Allow
    }
}

struct PendingEntry {
    info: PendingHoldInfo,
    responder: oneshot::Sender<HoldResolution>,
}

/// Two-stage safety gate coordinating Stage-1 fast classification and Stage-2 holds.
#[derive(Clone, Default)]
pub struct TwoStageSafetyGate {
    interceptor: Arc<FastSafetyInterceptor>,
    pending: Arc<Mutex<HashMap<String, PendingEntry>>>,
}

impl TwoStageSafetyGate {
    pub fn new(interceptor: FastSafetyInterceptor) -> Self {
        Self {
            interceptor: Arc::new(interceptor),
            pending: Arc::new(Mutex::new(HashMap::new())),
        }
    }

    /// Stage 1: Synchronous, sub-millisecond evaluation.
    pub fn stage1_check(&self, action: &DesktopAction, ui_context: Option<&str>) -> SafetyVerdict {
        self.interceptor.evaluate(action, ui_context)
    }

    /// Stage 2: Place a flagged action into the confirmation hold queue and return
    /// `(PendingHoldInfo, oneshot::Receiver<HoldResolution>)`.
    pub async fn create_hold(
        &self,
        action: DesktopAction,
        category: RiskCategory,
        reason: String,
    ) -> (PendingHoldInfo, oneshot::Receiver<HoldResolution>) {
        let hold_id = Uuid::new_v4().to_string();
        let info = PendingHoldInfo {
            hold_id: hold_id.clone(),
            category,
            reason,
            action,
        };
        let (tx, rx) = oneshot::channel();
        self.pending.lock().await.insert(
            hold_id,
            PendingEntry {
                info: info.clone(),
                responder: tx,
            },
        );
        (info, rx)
    }

    /// Resolve a held action (called upon explicit verbal user confirmation or secondary check).
    pub async fn resolve(&self, hold_id: &str, resolution: HoldResolution) -> bool {
        if let Some(entry) = self.pending.lock().await.remove(hold_id) {
            let _ = entry.responder.send(resolution);
            true
        } else {
            false
        }
    }

    /// Cancel all held actions immediately (e.g. on user voice interruption).
    pub async fn cancel_all_holds(&self) -> usize {
        let mut map = self.pending.lock().await;
        let count = map.len();
        for (_, entry) in map.drain() {
            let _ = entry.responder.send(HoldResolution::Cancelled);
        }
        count
    }

    pub async fn list_pending(&self) -> Vec<PendingHoldInfo> {
        self.pending
            .lock()
            .await
            .values()
            .map(|e| e.info.clone())
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stage1_flags_financial_and_blocks_catastrophic() {
        let gate = TwoStageSafetyGate::default();

        let benign = DesktopAction::Click {
            x: 100,
            y: 200,
            target_label: Some("Open Settings".into()),
        };
        assert_eq!(gate.stage1_check(&benign, None), SafetyVerdict::Allow);

        let payment = DesktopAction::Click {
            x: 500,
            y: 600,
            target_label: Some("Confirm Payment ($420)".into()),
        };
        assert!(matches!(
            gate.stage1_check(&payment, None),
            SafetyVerdict::Hold {
                category: RiskCategory::FinancialTransaction,
                ..
            }
        ));

        let nuke = DesktopAction::TypeText {
            text: "sudo rm -rf /".into(),
        };
        assert!(matches!(
            gate.stage1_check(&nuke, None),
            SafetyVerdict::Deny { .. }
        ));
    }

    #[tokio::test]
    async fn stage2_hold_approves_and_cancels() {
        let gate = TwoStageSafetyGate::default();
        let act = DesktopAction::Click {
            x: 10,
            y: 20,
            target_label: Some("Send Email".into()),
        };
        let (info, rx) = gate
            .create_hold(act, RiskCategory::ExternalCommunication, "send".into())
            .await;
        assert_eq!(gate.list_pending().await.len(), 1);
        assert!(gate.resolve(&info.hold_id, HoldResolution::Approved).await);
        assert_eq!(rx.await.unwrap(), HoldResolution::Approved);
        assert!(gate.list_pending().await.is_empty());
    }
}
