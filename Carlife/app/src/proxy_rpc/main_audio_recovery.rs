//! Coordinates hangup-triggered and manual CarPlay MainAudio recovery.
//!
//! Only a waiting hangup timer may be aborted. Once an acquire RPC starts
//! (`State::InFlight`), it runs on a detached task until its paired release
//! finishes and an RAII guard returns the slot to `State::Idle`.
use super::car_manager::CarManager;
use crate::{
    AppResult,
    config::{HangupRecoveryMode, MainAudioRecoveryAction},
    diagnostics::Diagnostics,
    monitor::Monitor,
};
use catplay_carplay::carplay_rx::AirPlayReceiverHandleRef;
use serde_json::{Value, json};
use std::{
    sync::{Arc, Mutex},
    time::Duration,
};
use tokio::{sync::oneshot, task::JoinHandle};

struct WaitingMeta {
    phone: u64,
    source: &'static str,
    mode: HangupRecoveryMode,
    delay_ms: Option<u32>,
    diagnostics: Arc<Diagnostics>,
}

enum State {
    Idle,
    Waiting {
        id: u64,
        meta: WaitingMeta,
        handle: JoinHandle<()>,
    },
    InFlight,
}

struct Inner {
    next_id: u64,
    state: State,
}

enum WaitDecision {
    Start,
    Skip,
    Cancelled,
}

pub(crate) struct MainAudioRecovery {
    inner: Mutex<Inner>,
}

impl Default for MainAudioRecovery {
    fn default() -> Self {
        Self {
            inner: Mutex::new(Inner {
                next_id: 0,
                state: State::Idle,
            }),
        }
    }
}

impl Drop for MainAudioRecovery {
    fn drop(&mut self) {
        if let State::Waiting { handle, .. } = &self.inner.get_mut().expect("main audio recovery mutex poisoned").state {
            handle.abort();
        }
    }
}

struct InFlightGuard(CarManager);

impl Drop for InFlightGuard {
    fn drop(&mut self) {
        let mut inner = self
            .0
            .0
            .main_audio_recovery
            .inner
            .lock()
            .expect("main audio recovery mutex poisoned");
        debug_assert!(matches!(inner.state, State::InFlight));
        if matches!(inner.state, State::InFlight) {
            inner.state = State::Idle;
        }
    }
}

impl MainAudioRecovery {
    pub(crate) fn cancel_waiting(&self, phone: Option<u64>, reason: &'static str) {
        let cancelled = {
            let mut inner = self.inner.lock().expect("main audio recovery mutex poisoned");
            let matches = matches!(
                &inner.state,
                State::Waiting { meta, .. } if phone.is_none_or(|target| meta.phone == target)
            );
            if matches {
                match std::mem::replace(&mut inner.state, State::Idle) {
                    State::Waiting { meta, handle, .. } => Some((meta, handle)),
                    _ => unreachable!(),
                }
            } else {
                None
            }
        };
        if let Some((meta, handle)) = cancelled {
            handle.abort();
            record_status(&meta.diagnostics, meta.source, meta.mode, meta.delay_ms, "skipped", None, Some(reason));
        }
    }

    pub(crate) fn start_manual(
        &self,
        link: &CarManager,
        session: AirPlayReceiverHandleRef,
        monitor: &Monitor,
        action: MainAudioRecoveryAction,
    ) -> AppResult<oneshot::Receiver<AppResult<Value>>> {
        let replaced = {
            let mut inner = self.inner.lock().expect("main audio recovery mutex poisoned");
            if matches!(inner.state, State::InFlight) {
                return Err("已有 CarPlay 主音频恢复正在运行".into());
            }
            match std::mem::replace(&mut inner.state, State::InFlight) {
                State::Waiting { meta, handle, .. } => Some((meta, handle)),
                State::Idle => None,
                State::InFlight => unreachable!(),
            }
        };
        if let Some((meta, handle)) = replaced {
            handle.abort();
            record_status(
                &meta.diagnostics,
                meta.source,
                meta.mode,
                meta.delay_ms,
                "skipped",
                None,
                Some("superseded by manual recovery"),
            );
        }
        monitor.diagnostics().timeline("app", "main_audio.recovery", || {
            json!({"source":"manual","mode":action.as_str(),"delay_ms":Value::Null,"step":"scheduled"})
        });
        let (tx, rx) = oneshot::channel();
        spawn_rpc(link.clone(), session, monitor.clone(), action, "manual", None, Some(tx));
        Ok(rx)
    }

    pub(crate) fn start_hangup(&self, link: &CarManager, phone: u64, session: AirPlayReceiverHandleRef, monitor: &Monitor) {
        let cfg = link.hangup_recovery();
        let Some(action) = cfg.mode.to_action() else {
            record_status(
                monitor.diagnostics(),
                "hangup",
                cfg.mode,
                Some(cfg.delay_ms),
                "skipped",
                None,
                Some("hangup recovery disabled"),
            );
            return;
        };
        if !link.can_auto_recover_main_audio(phone) {
            record_status(
                monitor.diagnostics(),
                "hangup",
                cfg.mode,
                Some(cfg.delay_ms),
                "skipped",
                None,
                Some("speech or call still active"),
            );
            return;
        }
        // When delay_ms == 0, changeModes runs concurrently with the modesChanged 200 OK; the default 1000 ms avoids that race.
        let mut inner = self.inner.lock().expect("main audio recovery mutex poisoned");
        if !matches!(inner.state, State::Idle) {
            drop(inner);
            record_status(
                monitor.diagnostics(),
                "hangup",
                cfg.mode,
                Some(cfg.delay_ms),
                "skipped",
                None,
                Some("已有 CarPlay 主音频恢复正在运行"),
            );
            return;
        }
        if cfg.delay_ms == 0 {
            inner.state = State::InFlight;
            drop(inner);
            monitor.diagnostics().timeline("app", "main_audio.recovery", || {
                json!({"source":"hangup","mode":action.as_str(),"delay_ms":cfg.delay_ms,"step":"scheduled"})
            });
            spawn_rpc(link.clone(), session, monitor.clone(), action, "hangup", Some(cfg.delay_ms), None);
            return;
        }
        inner.next_id += 1;
        let id = inner.next_id;
        let diagnostics = monitor.diagnostics().clone();
        let meta = WaitingMeta {
            phone,
            source: "hangup",
            mode: cfg.mode,
            delay_ms: Some(cfg.delay_ms),
            diagnostics: diagnostics.clone(),
        };
        let wait_link = link.clone();
        let wait_monitor = monitor.clone();
        let delay_ms = cfg.delay_ms;
        diagnostics.timeline("app", "main_audio.recovery", || {
            json!({"source":"hangup","mode":action.as_str(),"delay_ms":delay_ms,"step":"scheduled"})
        });
        let handle = tokio::spawn(async move {
            tokio::time::sleep(Duration::from_millis(delay_ms.into())).await;
            // Re-check gates before locking inner so main_audio_recovery and arbiter.voice() never nest.
            let allowed = wait_link.can_auto_recover_main_audio(phone);
            let decision = {
                let mut inner = wait_link
                    .0
                    .main_audio_recovery
                    .inner
                    .lock()
                    .expect("main audio recovery mutex poisoned");
                let is_mine = matches!(&inner.state, State::Waiting { id: active_id, .. } if *active_id == id);
                if !is_mine {
                    WaitDecision::Cancelled
                } else if allowed {
                    inner.state = State::InFlight;
                    WaitDecision::Start
                } else {
                    inner.state = State::Idle;
                    WaitDecision::Skip
                }
            };
            match decision {
                WaitDecision::Start => {
                    spawn_rpc(wait_link, session, wait_monitor, action, "hangup", Some(delay_ms), None);
                }
                WaitDecision::Skip => {
                    record_status(
                        wait_monitor.diagnostics(),
                        "hangup",
                        cfg.mode,
                        Some(delay_ms),
                        "skipped",
                        None,
                        Some("speech or call still active"),
                    );
                }
                WaitDecision::Cancelled => {}
            }
        });
        inner.state = State::Waiting { id, meta, handle };
    }

    #[cfg(test)]
    pub(crate) fn is_idle(&self) -> bool {
        matches!(self.inner.lock().expect("main audio recovery mutex poisoned").state, State::Idle)
    }
}

fn spawn_rpc(
    link: CarManager,
    session: AirPlayReceiverHandleRef,
    monitor: Monitor,
    action: MainAudioRecoveryAction,
    source: &'static str,
    delay_ms: Option<u32>,
    reply: Option<oneshot::Sender<AppResult<Value>>>,
) {
    let mode_cfg = match action {
        MainAudioRecoveryAction::Borrow => HangupRecoveryMode::Borrow,
        MainAudioRecoveryAction::Take => HangupRecoveryMode::Take,
    };
    tokio::spawn(async move {
        let guard = InFlightGuard(link);
        let result = super::rx_bridge::recover_main_audio(session, &monitor, action, source).await;
        let payload = match result {
            Ok(state) => {
                let main_audio = format!("{:?}", state.main_audio);
                record_status(
                    monitor.diagnostics(),
                    source,
                    mode_cfg,
                    delay_ms,
                    "ok",
                    Some(main_audio.clone()),
                    None,
                );
                Ok(json!({
                    "ok": true,
                    "action": "recover_main_audio",
                    "mode": action.as_str(),
                    "delay_ms": delay_ms,
                    "main_audio": main_audio,
                }))
            }
            Err(error) => {
                let message = error.to_string();
                record_status(
                    monitor.diagnostics(),
                    source,
                    mode_cfg,
                    delay_ms,
                    "error",
                    None,
                    Some(&message),
                );
                Err(error)
            }
        };
        // Reset to Idle before waking callers so is_idle() is true once await returns.
        drop(guard);
        if let Some(reply) = reply {
            let _ = reply.send(payload);
        }
    });
}

fn record_status(
    diagnostics: &Diagnostics,
    source: &'static str,
    mode: HangupRecoveryMode,
    delay_ms: Option<u32>,
    result: &'static str,
    main_audio: Option<String>,
    error: Option<&str>,
) {
    let at_ms = diagnostics.uptime_ms();
    diagnostics.set_status(
        "main_audio_recovery",
        json!({
            "source": source,
            "mode": mode.as_str(),
            "delay_ms": delay_ms,
            "result": result,
            "main_audio": main_audio,
            "error": error,
            "at_ms": at_ms,
        }),
    );
    if result == "skipped" {
        diagnostics.timeline("app", "main_audio.recovery", || {
            json!({
                "source": source,
                "mode": mode.as_str(),
                "delay_ms": delay_ms,
                "step": "skipped",
                "error": error,
            })
        });
    }
}

#[cfg(test)]
#[path = "../../tests/main_audio_recovery.rs"]
mod tests;
