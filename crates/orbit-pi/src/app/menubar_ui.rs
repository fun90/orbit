//! The menu-bar usage panel (macOS): a `PopUp` window hung under the status
//! item that shows the same provider quota cards as the top-bar popover.
//!
//! The panel is its own GPUI window (a non-activating `NSPanel`), so it opens
//! over whatever app is frontmost without bringing Orbit forward, and works
//! while the main window is closed. It owns no data: it views the parked
//! [`OrbitApp`] and repaints when the shell does. The pure decisions — the
//! title, the placement, the age label — live in `crate::menubar`.

use std::{
    cell::Cell,
    rc::Rc,
    time::{Duration, Instant},
};

use gpui::{
    canvas, size, App, Bounds, Entity, FocusHandle, Global, KeyDownEvent, Subscription,
    WindowBackgroundAppearance, WindowBounds, WindowHandle, WindowKind, WindowOptions,
};

use super::session::quota_provider_card;
use super::*;
use crate::menubar::{self, Age, Spend, SpendSummary, PANEL_W};
use crate::ui::style::text::num_font;
use crate::usage::format as usage_format;
use crate::theme::tokens::{panel, ButtonSize, DynamicSpacing, IconSize, TextSize};
use crate::toast::ToastKind;
use crate::tray::PanelAnchor;
use crate::ui::button::{Button, ButtonVariant, IconButton};
use crate::ui::popover::DismissGuard;
use crate::ui::prelude::*;

/// Data older than this is re-fetched when the panel opens.
const STALE_AFTER_MS: i64 = 5 * 60_000;

/// The open panel, if any, and the guard that stops the click which closed it
/// (by taking focus away) from opening it again on its own release.
#[derive(Default)]
struct PanelState {
    window: Option<WindowHandle<MenuBarPanel>>,
    dismissed: DismissGuard,
}

impl Global for PanelState {}

/// How often the alert rule looks at the quota cache. Snapshots land every
/// minute or so; a few seconds' delay on an alert is invisible.
const ALERT_CHECK_EVERY: Duration = Duration::from_secs(5);

impl OrbitApp {
    /// The status item's title for the current headline quota, unless the
    /// user turned it off.
    pub(crate) fn menu_bar_status(&self) -> Option<String> {
        if !self.menubar_prefs.show_title {
            return None;
        }
        menubar::status_text(&self.quota.headline(&self.model_provider))
    }

    /// Show the bridge's last readings until this launch's first snapshot
    /// lands (`quota::load_shared_cache`), so the cards and the menu-bar
    /// title are not blank. Called once from the app's startup path, not from
    /// `OrbitApp::new`, which tests use and which must not read the real home
    /// folder.
    pub(crate) fn seed_quota_from_shared_cache(&mut self) {
        self.quota.seed(crate::quota::load_shared_cache());
    }

    /// Post a notification for every quota window that newly passed the
    /// user's threshold or ran out (`quota_alerts::due_alerts`). Called from
    /// the heartbeat; does its work at most every [`ALERT_CHECK_EVERY`].
    pub(crate) fn check_quota_alerts(&mut self) {
        if !self.menubar_prefs.alerts {
            return;
        }
        // With every notification channel off nothing can be shown, so hold
        // the alert rather than mark it posted: it arrives once a channel is
        // turned back on, if the window is still past its threshold.
        let channels = self.notification_prefs;
        if !channels.desktop && !channels.sound && !channels.toasts {
            return;
        }
        let now = Instant::now();
        if self
            .quota_alerts_checked
            .is_some_and(|at| now.duration_since(at) < ALERT_CHECK_EVERY)
        {
            return;
        }
        self.quota_alerts_checked = Some(now);
        let now_ms = chrono::Local::now().timestamp_millis();
        let reports = self.quota.usage_reports(&self.model_provider);
        let alerts = crate::quota_alerts::due_alerts(
            &reports,
            self.menubar_prefs.alert_threshold,
            &self.quota_alerts,
            now_ms,
        );
        if alerts.is_empty() {
            return;
        }
        for alert in &alerts {
            let provider = crate::providers::provider_display_name(&alert.provider);
            let (title, kind) = match alert.level {
                crate::quota_alerts::Level::Threshold => (
                    tr!(
                        "menubar.alert_threshold",
                        provider = provider,
                        percent = alert.percent
                    ),
                    ToastKind::Warning,
                ),
                crate::quota_alerts::Level::Exhausted => (
                    tr!("menubar.alert_exhausted", provider = provider),
                    ToastKind::Error,
                ),
            };
            let body = super::session::quota_reset_hint(alert.resets_at, now_ms);
            self.post_notification(None, Some(&title), &alert.window_label, &body, kind);
        }
        self.quota_alerts.mark(&alerts, now_ms);
    }
}

/// Open the panel under `anchor`, or close it when it is already open.
pub(crate) fn toggle_menu_bar_panel(
    shell: Entity<OrbitApp>,
    anchor: Option<PanelAnchor>,
    cx: &mut App,
) {
    let open = cx.default_global::<PanelState>().window.take();
    if let Some(handle) = open {
        handle
            .update(cx, |_, window, _| window.remove_window())
            .ok();
        return;
    }
    if cx.global_mut::<PanelState>().dismissed.swallows() {
        return;
    }
    open_panel(shell, anchor, cx);
}

/// Close the panel if it is open (the main window is coming forward).
pub(crate) fn close_menu_bar_panel(cx: &mut App) {
    let Some(handle) = cx
        .try_global::<PanelState>()
        .and_then(|state| state.window)
    else {
        return;
    };
    cx.global_mut::<PanelState>().window = None;
    handle
        .update(cx, |_, window, _| window.remove_window())
        .ok();
}

fn open_panel(shell: Entity<OrbitApp>, anchor: Option<PanelAnchor>, cx: &mut App) {
    let display = anchor
        .and_then(|anchor| {
            cx.displays()
                .into_iter()
                .find(|display| u32::from(display.id()) == anchor.display)
        })
        .or_else(|| cx.primary_display());
    let Some(display) = display else {
        return;
    };
    let screen = display.bounds().size;
    let (display_w, display_h) = (f32::from(screen.width), f32::from(screen.height));
    // No frame to hang from: the top-right corner, where status items live.
    let (x, y) = match anchor {
        Some(anchor) => menubar::panel_origin(&anchor, display_w),
        None => (display_w - PANEL_W - 8., 28.),
    };
    let max_h = menubar::panel_max_height(y, display_h);

    // Fetch again if what the shell holds is old; the cards show what is
    // there meanwhile, with its age in the header.
    shell.update(cx, |app, cx| {
        let now = chrono::Local::now().timestamp_millis();
        let reports = app.quota.usage_reports(&app.model_provider);
        let stale = match reports.iter().filter_map(|report| report.fetched_at).max() {
            Some(newest) => now - newest >= STALE_AFTER_MS,
            None => true,
        };
        if stale {
            app.quota_refresh(cx);
        }
        // Spend comes from the Usage page's index of pi's session files; ask
        // for a fresh scan (rate-limited inside the page; off the UI thread).
        app.usage.update(cx, |page, cx| page.mark_stale(cx));
    });

    let options = WindowOptions {
        // Opened at its tallest and fitted to its content on the first frame.
        // The window is clear, so the part the card does not cover is never
        // seen before the fit.
        window_bounds: Some(WindowBounds::Windowed(Bounds {
            origin: point(px(x), px(y)),
            size: size(px(PANEL_W), px(max_h)),
        })),
        titlebar: None,
        focus: true,
        show: true,
        kind: WindowKind::PopUp,
        is_movable: false,
        is_resizable: false,
        is_minimizable: false,
        display_id: Some(display.id()),
        window_background: WindowBackgroundAppearance::Transparent,
        app_id: Some("dev.orbit.pi".into()),
        ..Default::default()
    };
    let opened = cx.open_window(options, |window, cx| {
        cx.new(|cx| MenuBarPanel::new(shell, max_h, window, cx))
    });
    match opened {
        Ok(handle) => cx.global_mut::<PanelState>().window = Some(handle),
        Err(err) => eprintln!("Orbit: could not open the usage panel: {err}"),
    }
}

/// The panel's root view.
pub(crate) struct MenuBarPanel {
    shell: Entity<OrbitApp>,
    focus: FocusHandle,
    max_h: f32,
    /// The content height the window was last fitted to.
    fitted: Rc<Cell<f32>>,
    /// The spend fold, kept until the usage index or the day changes: the
    /// panel repaints with the shell, far more often than either moves.
    spend: Option<(SpendKey, SpendSummary)>,
    _repaint: Subscription,
    _usage: Subscription,
    _activation: Subscription,
}

impl MenuBarPanel {
    fn new(
        shell: Entity<OrbitApp>,
        max_h: f32,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let focus = cx.focus_handle();
        window.focus(&focus);
        // The shell notifies whenever its state moves (a quota snapshot, a
        // refresh finishing); the panel shows that state, so it follows.
        let repaint = cx.observe(&shell, |_, _, cx| cx.notify());
        // A finished usage scan lands on the Usage page, not the shell.
        let usage = shell.read(cx).usage.clone();
        let usage = cx.observe(&usage, |_, _, cx| cx.notify());
        // A click anywhere else takes key status from the panel: that is the
        // outside click that closes it.
        let activation = cx.observe_window_activation(window, |_, window, cx| {
            if !window.is_window_active() {
                dismiss(window, cx, true);
            }
        });
        Self {
            shell,
            focus,
            max_h,
            fitted: Rc::new(Cell::new(max_h)),
            spend: None,
            _repaint: repaint,
            _usage: usage,
            _activation: activation,
        }
    }
}

/// What a cached [`SpendSummary`] was folded from: the index's scan time and
/// the local day it was folded on.
type SpendKey = (i64, i64);

impl MenuBarPanel {
    /// Today / this week / seven days of spend, or `None` before the first
    /// usage scan lands.
    fn spend_summary(&mut self, cx: &App) -> Option<SpendSummary> {
        let page = self.shell.read(cx).usage.read(cx);
        let index = page.index()?;
        let now = chrono::Local::now().timestamp_millis();
        let key = (
            index.scanned_at_ms,
            crate::usage::model::local_day_start(now),
        );
        if let Some((cached, summary)) = &self.spend {
            if *cached == key {
                return Some(summary.clone());
            }
        }
        let summary = menubar::spend_summary(&index.requests, now);
        self.spend = Some((key, summary.clone()));
        Some(summary)
    }
}

/// Close the panel from inside its own window. `outside` arms the guard so
/// the status-item click that caused it does not reopen the panel.
fn dismiss(window: &mut Window, cx: &mut App, outside: bool) {
    let state = cx.default_global::<PanelState>();
    state.window = None;
    if outside {
        state.dismissed.arm();
    }
    window.remove_window();
}

/// Close the panel, then run `then` against the app once the window is gone.
fn dismiss_then(window: &mut Window, cx: &mut App, then: impl FnOnce(&mut App) + 'static) {
    dismiss(window, cx, false);
    cx.defer(then);
}

impl Render for MenuBarPanel {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = *theme::get(cx);
        let spend = self.spend_summary(cx).map(|summary| spend_strip(&summary, theme));
        let shell = self.shell.clone();
        let app = self.shell.read(cx);

        let reports = app.quota.usage_reports(&app.model_provider);
        let hidden = &app.hidden_quota_providers;
        let visible: Vec<&QuotaReport> = reports
            .into_iter()
            .filter(|report| !hidden.contains(&report.provider))
            .collect();
        let age = menubar::freshest_age(&visible, chrono::Local::now().timestamp_millis());

        let refresh_icon = refresh_glyph(
            "menubar-refresh-spin",
            ButtonSize::Medium.icon_size().px(&theme),
            app.quota_refreshing,
            theme.text_secondary,
            theme,
        );
        let refresh = IconButton::glyph("menubar-refresh", refresh_icon)
            .size(ButtonSize::Medium)
            .tip(tr!("common.refresh"))
            .on_mouse_up(&theme, {
                let shell = shell.clone();
                move |_, _, cx| shell.update(cx, |app, cx| app.quota_refresh(cx))
            });

        let mut heading = div().flex().flex_col().gap(px(1.)).child(
            div()
                .text_size(TextSize::Default.px(&theme))
                .font_weight(FontWeight::MEDIUM)
                .text_color(theme.text_primary)
                .child(tr!("menu.usage")),
        );
        if let Some(age) = age {
            heading = heading.child(
                div()
                    .text_size(TextSize::XSmall.px(&theme))
                    .text_color(theme.text_secondary)
                    .child(age_label(age)),
            );
        }
        let header = div()
            .flex_none()
            .px(DynamicSpacing::Base12.px(&theme))
            .py(px(10.))
            .border_b_1()
            .border_color(theme.hairline())
            .flex()
            .items_center()
            .gap(DynamicSpacing::Base08.px(&theme))
            .child(heading)
            .child(div().flex_1())
            .child(refresh);

        // The list is the part that scrolls: header and footer stay put, and
        // `min_h_0` lets it give way once the card reaches its cap.
        let mut body = div()
            .id("menubar-body")
            .min_h_0()
            .overflow_y_scroll()
            .p(DynamicSpacing::Base08.px(&theme))
            .flex()
            .flex_col()
            .gap(DynamicSpacing::Base08.px(&theme))
            .children(
                visible
                    .iter()
                    .map(|report| quota_provider_card(app, report, theme, false, None)),
            );
        if visible.is_empty() {
            body = body.child(
                div()
                    .w_full()
                    .py(DynamicSpacing::Base16.px(&theme))
                    .flex()
                    .flex_col()
                    .items_center()
                    .gap(DynamicSpacing::Base06.px(&theme))
                    .child(icon(
                        "icons/spark.svg",
                        IconSize::Medium.px(&theme),
                        theme.text_muted,
                    ))
                    .child(
                        div()
                            .text_size(TextSize::Small.px(&theme))
                            .text_color(theme.text_secondary)
                            .child(tr!("session.no_provider_usage")),
                    ),
            );
        }

        let footer_button = |id: &'static str, label: String| {
            Button::new(id, ButtonVariant::Ghost)
                .size(ButtonSize::Default)
                .render(&theme)
                .child(label)
        };
        let footer = div()
            .flex_none()
            .px(DynamicSpacing::Base06.px(&theme))
            .py(DynamicSpacing::Base06.px(&theme))
            .border_t_1()
            .border_color(theme.hairline())
            .flex()
            .items_center()
            .gap(DynamicSpacing::Base04.px(&theme))
            .child(
                footer_button("menubar-show", tr!("tray.show_orbit")).on_mouse_up(
                    MouseButton::Left,
                    |_, window, cx| {
                        dismiss_then(window, cx, |cx| {
                            crate::main_window::reveal(cx);
                        })
                    },
                ),
            )
            .child(
                footer_button("menubar-usage", tr!("menubar.usage_details")).on_mouse_up(
                    MouseButton::Left,
                    move |_, window, cx| {
                        let shell = shell.clone();
                        dismiss_then(window, cx, move |cx| {
                            crate::main_window::reveal(cx);
                            shell.update(cx, |app, cx| app.open_usage(cx));
                        })
                    },
                ),
            )
            .child(div().flex_1())
            .child(
                footer_button("menubar-quit", tr!("tray.quit_orbit")).on_mouse_up(
                    MouseButton::Left,
                    |_, window, cx| dismiss_then(window, cx, crate::main_window::request_quit),
                ),
            );

        // Measure the card on each frame and fit the window to it once the
        // frame is done (resizing mid-draw would re-enter the window).
        let fitted = self.fitted.clone();
        let measure = canvas(
            move |bounds, window, cx| {
                let height = f32::from(bounds.size.height).ceil();
                if (height - fitted.get()).abs() < 0.5 || height < 1. {
                    return;
                }
                fitted.set(height);
                let handle = window.window_handle();
                cx.defer(move |cx| {
                    handle
                        .update(cx, |_, window, _| {
                            crate::tray::fit_panel_height(window, height)
                        })
                        .ok();
                });
            },
            |_, _, _, _| {},
        )
        .absolute()
        .size_full();

        // Bespoke: this card *is* a window, so it takes the floating surface's
        // fill, radius and hairline but not its frost — a backdrop blur here
        // would sample the window's own clear pixels, not the desktop — and
        // not its drop shadow, which the window edge would clip.
        let card = div()
            .relative()
            .w_full()
            .flex_none()
            .max_h(px(self.max_h))
            .flex()
            .flex_col()
            .overflow_hidden()
            .bg(theme.surface_elevated)
            .rounded(panel::RADIUS.px(&theme))
            .border_1()
            .border_color(theme.border_strong)
            .font_family(theme::ui_font_family())
            .child(header)
            .children(spend)
            .child(body)
            .child(footer)
            .child(measure);

        div()
            .id("menubar-panel")
            .debug_selector(|| "menubar-panel".to_string())
            .track_focus(&self.focus)
            .size_full()
            .flex()
            .flex_col()
            .on_key_down(cx.listener(|_, event: &KeyDownEvent, window, cx| {
                if event.keystroke.key == "escape" {
                    dismiss(window, cx, false);
                }
            }))
            .child(card)
    }
}

/// Today and this week's spend beside a seven-day bar strip. Bars plot cost
/// when any request this week was priced, otherwise tokens, so a run on an
/// unpriced model still shows its shape.
fn spend_strip(summary: &SpendSummary, theme: Theme) -> AnyElement {
    const BAR_H: f32 = 28.;
    let by_cost = summary.week.priced > 0;
    let value = |spend: &Spend| {
        if by_cost {
            spend.cost_usd
        } else {
            spend.tokens as f64
        }
    };
    let peak = summary.days.iter().map(value).fold(0.0_f64, f64::max);
    let last = summary.days.len() - 1;
    let bars = div()
        .flex_none()
        .h(px(BAR_H))
        .flex()
        .items_end()
        .gap(px(3.))
        .children(summary.days.iter().enumerate().map(|(slot, day)| {
            let share = if peak > 0. { value(day) / peak } else { 0. };
            let fill = if slot == last {
                theme.accent
            } else {
                theme.text_muted.opacity(0.35)
            };
            div()
                .w(px(6.))
                .h(px((share as f32 * BAR_H).max(2.)))
                .rounded(px(2.))
                .bg(fill)
        }));
    let period = |label: String, spend: &Spend| {
        let cost = if spend.priced == 0 {
            "—".to_string()
        } else if spend.partial() {
            tr!(
                "menubar.cost_floor",
                cost = usage_format::cost(spend.cost_usd)
            )
        } else {
            usage_format::cost(spend.cost_usd)
        };
        div()
            .flex()
            .flex_col()
            .gap(px(1.))
            .child(
                div()
                    .text_size(TextSize::XSmall.px(&theme))
                    .text_color(theme.text_secondary)
                    .child(label),
            )
            .child(
                div()
                    .font(num_font())
                    .text_size(TextSize::Default.px(&theme))
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(theme.text_primary)
                    .child(cost),
            )
            .child(
                div()
                    .text_size(TextSize::XSmall.px(&theme))
                    .text_color(theme.text_muted)
                    .child(tr!(
                        "menubar.tokens",
                        count = usage_format::compact(spend.tokens)
                    )),
            )
    };
    div()
        .flex_none()
        .px(DynamicSpacing::Base12.px(&theme))
        .py(px(10.))
        .border_b_1()
        .border_color(theme.hairline())
        .flex()
        .items_end()
        .gap(DynamicSpacing::Base16.px(&theme))
        .child(period(tr!("menubar.today"), &summary.today))
        .child(period(tr!("menubar.this_week"), &summary.week))
        .child(div().flex_1())
        .child(bars)
        .into_any_element()
}

/// "Updated 4m ago" for the header.
fn age_label(age: Age) -> String {
    match age {
        Age::Now => tr!("menubar.updated_now"),
        Age::Minutes(minutes) => tr!("menubar.updated_minutes", minutes = minutes),
        Age::Hours(hours) => tr!("menubar.updated_hours", hours = hours),
        Age::Days(days) => tr!("menubar.updated_days", days = days),
    }
}
