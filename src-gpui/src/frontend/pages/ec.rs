//! EC / fans page: Clevo Embedded Controller readings and controls.
//!
//! The page keeps its latest snapshot in a small process-wide state so the
//! render path never blocks on the privileged service. Requests run on the
//! blocking thread pool through `argus_service::ec_*` helpers.

use super::*;
use crate::frontend::widgets::{ButtonExt, Tone};
use argus_core::hardware::ec::{EcFanMode, EcPowerMode, EcSnapshot};
use std::sync::{Mutex, OnceLock, PoisonError};
use std::time::{Duration, Instant};

#[derive(Clone, Copy, Debug)]
enum EcAction {
    Power(EcPowerMode),
    Fan(EcFanMode),
    Kb(u8),
}

#[derive(Default)]
struct EcUiState {
    snapshot: EcSnapshot,
    loading: bool,
    last_poll: Option<Instant>,
    pending: bool,
    message: Option<String>,
}

static STATE: OnceLock<Mutex<EcUiState>> = OnceLock::new();

fn state() -> std::sync::MutexGuard<'static, EcUiState> {
    STATE
        .get_or_init(|| Mutex::new(EcUiState::default()))
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
}

fn begin_poll() -> bool {
    let mut s = state();
    if s.loading || s.pending {
        return false;
    }
    if s.last_poll
        .is_some_and(|at| at.elapsed() < Duration::from_secs(2))
    {
        return false;
    }
    s.loading = true;
    s.last_poll = Some(Instant::now());
    true
}

fn finish_poll(snapshot: EcSnapshot) {
    let mut s = state();
    s.snapshot = snapshot;
    s.loading = false;
    s.last_poll = Some(Instant::now());
}

fn begin_action() -> bool {
    let mut s = state();
    if s.pending {
        return false;
    }
    s.pending = true;
    s.message = None;
    true
}

fn finish_action(ok: bool) {
    let mut s = state();
    s.pending = false;
    s.message = Some(theme::label(if ok {
        "shell.ec.applied"
    } else {
        "shell.ec.failed"
    }));
    s.last_poll = None;
}

impl Desktop {
    pub(in crate::frontend) fn poll_ec(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !begin_poll() {
            return;
        }
        cx.spawn_in(window, async move |this, cx| {
            let snapshot = smol::unblock(argus_service::ec_snapshot).await;
            finish_poll(snapshot);
            let _ = this.update_in(cx, |_, _, cx| cx.notify());
        })
        .detach();
    }

    fn ec_action(&mut self, action: EcAction, window: &mut Window, cx: &mut Context<Self>) {
        if !begin_action() {
            return;
        }
        cx.spawn_in(window, async move |this, cx| {
            let ok = smol::unblock(move || match action {
                EcAction::Power(mode) => argus_service::ec_set_power_mode(mode).is_ok(),
                EcAction::Fan(mode) => argus_service::ec_set_fan_mode(mode).is_ok(),
                EcAction::Kb(level) => argus_service::ec_set_kb_brightness(level).is_ok(),
            })
            .await;
            finish_action(ok);
            let _ = this.update_in(cx, |_, _, cx| cx.notify());
        })
        .detach();
        cx.notify();
    }

    pub(in crate::frontend) fn ec_view(
        &mut self,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let p = self.nav.palette;
        let (snapshot, pending, message) = {
            let s = state();
            (s.snapshot.clone(), s.pending, s.message.clone())
        };
        let card = |title: String, cx: &mut Context<Self>| {
            let _ = cx;
            div()
                .flex()
                .flex_col()
                .gap(px(10.))
                .p(px(16.))
                .rounded(px(8.))
                .border_1()
                .border_color(p.stroke)
                .bg(p.layer)
                .child(
                    div()
                        .text_size(theme::font(14.))
                        .font_weight(theme::LABEL_WEIGHT)
                        .child(title),
                )
        };
        let value = |v: Option<u32>, unit: &str| match v {
            Some(v) => format!("{v}{unit}"),
            None => "—".to_string(),
        };
        let fan_line = |label: &str, rpm: Option<u32>, duty: Option<u8>| {
            let rpm_text = rpm
                .map(|r| format!("{r} RPM"))
                .unwrap_or_else(|| "—".into());
            let duty_text = duty.map(|d| format!("{d}%")).unwrap_or_else(|| "—".into());
            div()
                .flex()
                .gap(px(12.))
                .child(div().text_color(p.muted).child(label.to_string()))
                .child(format!("{rpm_text} · {duty_text}"))
        };
        let status = if snapshot.available {
            let mut col = card(theme::label("shell.ec.status"), cx);
            col = col
                .child(format!(
                    "{} {}",
                    theme::label("shell.ec.cpuTemp"),
                    value(snapshot.cpu_temp_c.map(u32::from), " °C")
                ))
                .child(format!(
                    "{} {}",
                    theme::label("shell.ec.secondaryTemp"),
                    value(snapshot.secondary_temp_c.map(u32::from), " °C")
                ))
                .child(fan_line(
                    &theme::label("shell.ec.cpuFan"),
                    snapshot.cpu_fan_rpm,
                    snapshot.cpu_fan_duty,
                ))
                .child(fan_line(
                    &theme::label("shell.ec.gpuFan"),
                    snapshot.gpu_fan_rpm,
                    snapshot.gpu_fan_duty,
                ))
                .child(format!(
                    "{} {} / {}",
                    theme::label("shell.ec.battery"),
                    snapshot
                        .battery_model
                        .clone()
                        .unwrap_or_else(|| "—".into()),
                    snapshot
                        .battery_chemistry
                        .clone()
                        .unwrap_or_else(|| "—".into())
                ))
                .child(format!(
                    "{} {}",
                    theme::label("shell.ec.kbBrightness"),
                    value(snapshot.kb_brightness, "")
                ));
            col.into_any_element()
        } else {
            card(theme::label("shell.ec.status"), cx)
                .child(
                    div()
                        .text_color(p.muted)
                        .child(theme::label("shell.ec.unavailable")),
                )
                .into_any_element()
        };

        let power_buttons = div()
            .flex()
            .flex_wrap()
            .gap(px(8.))
            .child(self.btn("ec-power-quiet", theme::label("shell.ec.mode.quiet"), None, Tone::Plain).on_click(cx.listener(|this, _, window, cx| this.ec_action(EcAction::Power(EcPowerMode::Quiet), window, cx))))
            .child(self.btn("ec-power-powersaving", theme::label("shell.ec.mode.powersaving"), None, Tone::Plain).on_click(cx.listener(|this, _, window, cx| this.ec_action(EcAction::Power(EcPowerMode::PowerSaving), window, cx))))
            .child(self.btn("ec-power-entertainment", theme::label("shell.ec.mode.entertainment"), None, Tone::Accent).on_click(cx.listener(|this, _, window, cx| this.ec_action(EcAction::Power(EcPowerMode::Entertainment), window, cx))))
            .child(self.btn("ec-power-performance", theme::label("shell.ec.mode.performance"), None, Tone::Plain).on_click(cx.listener(|this, _, window, cx| this.ec_action(EcAction::Power(EcPowerMode::Performance), window, cx))));
        let power = card(theme::label("shell.ec.power"), cx).child(power_buttons);

        let fan_buttons = div()
            .flex()
            .flex_wrap()
            .gap(px(8.))
            .child(self.btn("ec-fan-auto", theme::label("shell.ec.fan.auto"), None, Tone::Plain).on_click(cx.listener(|this, _, window, cx| this.ec_action(EcAction::Fan(EcFanMode::Auto), window, cx))))
            .child(self.btn("ec-fan-max", theme::label("shell.ec.fan.max"), None, Tone::Plain).on_click(cx.listener(|this, _, window, cx| this.ec_action(EcAction::Fan(EcFanMode::Max), window, cx))))
            .child(self.btn("ec-fan-silent", theme::label("shell.ec.fan.silent"), None, Tone::Plain).on_click(cx.listener(|this, _, window, cx| this.ec_action(EcAction::Fan(EcFanMode::Silent), window, cx))))
            .child(self.btn("ec-fan-maxq", theme::label("shell.ec.fan.maxq"), None, Tone::Plain).on_click(cx.listener(|this, _, window, cx| this.ec_action(EcAction::Fan(EcFanMode::MaxQ), window, cx))));
        let fan = card(theme::label("shell.ec.fans"), cx).child(fan_buttons);

        let kb_buttons = div()
            .flex()
            .flex_wrap()
            .gap(px(8.))
            .child(self.btn("ec-kb-0", theme::label("shell.ec.kb.off"), None, Tone::Plain).on_click(cx.listener(|this, _, window, cx| this.ec_action(EcAction::Kb(0), window, cx))))
            .child(self.btn("ec-kb-1", theme::label("shell.ec.kb.low"), None, Tone::Plain).on_click(cx.listener(|this, _, window, cx| this.ec_action(EcAction::Kb(1), window, cx))))
            .child(self.btn("ec-kb-2", theme::label("shell.ec.kb.medium"), None, Tone::Plain).on_click(cx.listener(|this, _, window, cx| this.ec_action(EcAction::Kb(2), window, cx))))
            .child(self.btn("ec-kb-3", theme::label("shell.ec.kb.high"), None, Tone::Plain).on_click(cx.listener(|this, _, window, cx| this.ec_action(EcAction::Kb(3), window, cx))));
        let kb = card(theme::label("shell.ec.keyboard"), cx).child(kb_buttons);

        let mut column = div()
            .w_full()
            .max_w(px(720.))
            .p(px(24.))
            .flex()
            .flex_col()
            .gap(px(14.))
            .child(status)
            .child(power)
            .child(fan)
            .child(kb);
        if pending {
            column = column.child(
                div()
                    .text_color(p.muted)
                    .child(theme::label("shell.ec.working")),
            );
        } else if let Some(message) = message {
            column = column.child(div().text_color(p.muted).child(message));
        }
        div()
            .size_full()
            .min_h_0()
            .flex()
            .justify_center()
            .child(column)
            .into_any_element()
    }
}
