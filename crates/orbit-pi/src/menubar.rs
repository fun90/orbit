//! The menu-bar usage panel's pure half: what the status item's title says,
//! where the panel opens under it, and how old the numbers are.
//!
//! The panel itself is a GPUI `PopUp` window (`app/menubar_ui.rs`) and the
//! status item is AppKit (`tray/macos.rs`); both read their geometry and text
//! from here so the decisions are testable without a window.

use orbit_rpc::QuotaReport;

use crate::quota::QuotaHeadline;
use crate::tray::PanelAnchor;
use crate::usage::model::{local_day_start, local_week_start, UsageRecord};

/// The panel's fixed width, in points.
pub const PANEL_W: f32 = 340.;
/// The tallest the panel grows before its provider list scrolls.
pub const PANEL_MAX_H: f32 = 560.;
/// Gap between the menu bar's bottom edge and the panel's top.
const GAP: f32 = 4.;
/// Closest the panel comes to a display edge.
const EDGE: f32 = 8.;

/// Settings → General → Usage in the menu bar, persisted in
/// `~/.orbit-pi/menubar.json`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Prefs {
    /// Put the headline quota beside the menu-bar icon (macOS).
    pub show_title: bool,
    /// Notify when a quota window passes `alert_threshold` or runs out.
    pub alerts: bool,
    /// Percent used that triggers the first alert; one of
    /// [`crate::quota_alerts::THRESHOLDS`].
    pub alert_threshold: u8,
}

impl Default for Prefs {
    fn default() -> Self {
        Self {
            show_title: true,
            alerts: true,
            alert_threshold: crate::quota_alerts::DEFAULT_THRESHOLD,
        }
    }
}

impl Prefs {
    fn path() -> std::path::PathBuf {
        crate::platform::home_dir()
            .join(".orbit-pi")
            .join("menubar.json")
    }

    pub fn load() -> Self {
        std::fs::read_to_string(Self::path())
            .ok()
            .and_then(|raw| serde_json::from_str::<serde_json::Value>(&raw).ok())
            .map(|value| Self::from_value(&value))
            .unwrap_or_default()
    }

    /// Field by field, falling back to the default, so a partial or
    /// hand-edited file never switches something off by accident. A threshold
    /// outside the offered set is ignored for the same reason.
    fn from_value(value: &serde_json::Value) -> Self {
        let mut prefs = Self::default();
        if let Some(on) = value.get("showTitle").and_then(serde_json::Value::as_bool) {
            prefs.show_title = on;
        }
        if let Some(on) = value.get("alerts").and_then(serde_json::Value::as_bool) {
            prefs.alerts = on;
        }
        if let Some(threshold) = value
            .get("alertThreshold")
            .and_then(serde_json::Value::as_u64)
            .and_then(|t| u8::try_from(t).ok())
            .filter(|t| crate::quota_alerts::THRESHOLDS.contains(t))
        {
            prefs.alert_threshold = threshold;
        }
        prefs
    }

    fn to_value(self) -> serde_json::Value {
        serde_json::json!({
            "showTitle": self.show_title,
            "alerts": self.alerts,
            "alertThreshold": self.alert_threshold,
        })
    }

    pub fn persist(self) {
        let bytes = self.to_value().to_string();
        if let Err(err) = crate::subagent_file::write_atomic(&Self::path(), bytes.as_bytes()) {
            eprintln!("Orbit: could not save menu-bar settings: {err}");
        }
    }
}

/// The status item's title beside the icon: the headline window's used
/// percentage (`62%`). `None` leaves the icon alone — a balance or a quiet
/// headline has no single number worth a menu-bar slot, and the panel carries
/// the detail.
pub fn status_text(headline: &QuotaHeadline<'_>) -> Option<String> {
    match headline {
        QuotaHeadline::Window { window, .. } => {
            let fraction = window.fraction()?;
            Some(format!("{:.0}%", fraction * 100.))
        }
        QuotaHeadline::Balance { .. } | QuotaHeadline::Quiet => None,
    }
}

/// Where the panel opens, relative to the top-left of the status item's
/// display: centred under the item, kept [`EDGE`] clear of the display's
/// sides, and hung [`GAP`] below the menu bar.
pub fn panel_origin(anchor: &PanelAnchor, display_w: f32) -> (f32, f32) {
    let centred = anchor.x + anchor.width / 2. - PANEL_W / 2.;
    let max_x = (display_w - PANEL_W - EDGE).max(EDGE);
    (centred.clamp(EDGE, max_x), anchor.bottom + GAP)
}

/// The height the panel may use on a display of height `display_h` when its
/// top sits at `top`: [`PANEL_MAX_H`], or less on a short display.
pub fn panel_max_height(top: f32, display_h: f32) -> f32 {
    (display_h - top - EDGE).clamp(160., PANEL_MAX_H)
}

/// How long ago the newest report was fetched, in the coarsest unit that
/// still reads at a glance.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Age {
    Now,
    Minutes(i64),
    Hours(i64),
    Days(i64),
}

/// The age of the freshest report, or `None` when no report carries a fetch
/// time. `now_ms` is injected to keep it a pure function.
pub fn freshest_age(reports: &[&QuotaReport], now_ms: i64) -> Option<Age> {
    let newest = reports.iter().filter_map(|report| report.fetched_at).max()?;
    let secs = now_ms.saturating_sub(newest).max(0) / 1000;
    Some(match secs {
        0..=59 => Age::Now,
        60..=3599 => Age::Minutes(secs / 60),
        3600..=86_399 => Age::Hours(secs / 3600),
        _ => Age::Days(secs / 86_400),
    })
}

/// Spend over one period, from pi's own per-request records.
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct Spend {
    pub requests: u64,
    pub tokens: u64,
    /// Sum of the costs pi recorded.
    pub cost_usd: f64,
    /// Requests that carried a cost. Fewer than `requests` means the cost is
    /// a floor (a model with no price table), and the UI says so.
    pub priced: u64,
}

impl Spend {
    fn add(&mut self, record: &UsageRecord) {
        self.requests += 1;
        self.tokens += record.tokens.total;
        if let Some(cost) = record.cost_usd {
            self.cost_usd += cost;
            self.priced += 1;
        }
    }

    /// Whether some requests carried no cost, so `cost_usd` is a floor.
    pub fn partial(&self) -> bool {
        self.priced < self.requests
    }
}

/// How many days the panel's bar strip covers, today last.
pub const SPEND_DAYS: usize = 7;

/// Today, this week (from Monday, local time) and the last [`SPEND_DAYS`]
/// local days, today last.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct SpendSummary {
    pub today: Spend,
    pub week: Spend,
    pub days: [Spend; SPEND_DAYS],
}

/// Fold `records` into a [`SpendSummary`] for `now_ms`. Day edges are local
/// midnights, found by stepping back one millisecond from each, so a DST day
/// keeps its real length.
pub fn spend_summary(records: &[UsageRecord], now_ms: i64) -> SpendSummary {
    let today = local_day_start(now_ms);
    let week = local_week_start(now_ms);
    let mut starts = [today; SPEND_DAYS];
    for slot in (0..SPEND_DAYS - 1).rev() {
        starts[slot] = local_day_start(starts[slot + 1] - 1);
    }
    let mut summary = SpendSummary::default();
    for record in records.iter().filter(|record| record.ts_ms <= now_ms) {
        let ts = record.ts_ms;
        if ts >= today {
            summary.today.add(record);
        }
        if ts >= week {
            summary.week.add(record);
        }
        if ts >= starts[0] {
            let slot = starts.iter().rposition(|start| ts >= *start).unwrap_or(0);
            summary.days[slot].add(record);
        }
    }
    summary
}

#[cfg(test)]
mod tests {
    use super::*;
    use orbit_rpc::{QuotaKind, QuotaWindow};

    fn window(percent: Option<f32>) -> QuotaWindow {
        QuotaWindow {
            id: "five_hour".into(),
            label: "5-hour".into(),
            used_percent: percent,
            used: None,
            limit: None,
            unit: None,
            resets_at: None,
            window_ms: None,
        }
    }

    fn report(fetched_at: Option<i64>) -> QuotaReport {
        QuotaReport {
            provider: "anthropic".into(),
            kind: QuotaKind::Subscription,
            plan: None,
            windows: vec![],
            balances: vec![],
            note: None,
            fetched_at,
            error: None,
        }
    }

    #[test]
    fn the_title_is_the_headline_windows_percentage() {
        let r = report(None);
        let w = window(Some(61.6));
        assert_eq!(
            status_text(&QuotaHeadline::Window {
                report: &r,
                window: &w
            })
            .as_deref(),
            Some("62%")
        );
        let unmetered = window(None);
        assert_eq!(
            status_text(&QuotaHeadline::Window {
                report: &r,
                window: &unmetered
            }),
            None,
            "a window without a number leaves the icon alone"
        );
        assert_eq!(status_text(&QuotaHeadline::Quiet), None);
    }

    #[test]
    fn the_panel_centres_under_the_item_and_stays_on_screen() {
        let anchor = |x| PanelAnchor {
            display: 1,
            x,
            width: 40.,
            bottom: 24.,
        };
        // Centred under an item in the middle of the bar.
        assert_eq!(panel_origin(&anchor(1000.), 1512.), (850., 28.));
        // An item near the right edge pushes the panel left, not off screen.
        let (x, _) = panel_origin(&anchor(1480.), 1512.);
        assert_eq!(x, 1512. - PANEL_W - EDGE);
        // And near the left edge it stops at the margin.
        assert_eq!(panel_origin(&anchor(0.), 1512.).0, EDGE);
    }

    #[test]
    fn a_short_display_shrinks_the_panel() {
        assert_eq!(panel_max_height(28., 982.), PANEL_MAX_H);
        assert_eq!(panel_max_height(28., 400.), 400. - 28. - EDGE);
    }

    #[test]
    fn age_reads_the_freshest_report() {
        let now = 1_000_000_000_000;
        let old = report(Some(now - 3 * 3_600_000));
        let fresh = report(Some(now - 5 * 60_000));
        let none = report(None);
        assert_eq!(freshest_age(&[&old, &fresh], now), Some(Age::Minutes(5)));
        assert_eq!(freshest_age(&[&old], now), Some(Age::Hours(3)));
        assert_eq!(freshest_age(&[&none], now), None);
        assert_eq!(
            freshest_age(&[&report(Some(now + 5_000))], now),
            Some(Age::Now),
            "a clock skewed ahead never reads as negative"
        );
    }

    fn spent(ts_ms: i64, cost: Option<f64>) -> UsageRecord {
        use crate::usage::model::{Outcome, TokenCounts};
        UsageRecord {
            ts_ms,
            session: 0,
            model: 0,
            tokens: TokenCounts {
                total: 1_000,
                ..Default::default()
            },
            reasoning: None,
            cost_usd: cost,
            duration_ms: None,
            outcome: Outcome::Stop,
        }
    }

    #[test]
    fn spend_splits_today_week_and_days() {
        let now = local_day_start(chrono::Local::now().timestamp_millis()) + 12 * 3_600_000;
        let today = local_day_start(now);
        let yesterday = local_day_start(today - 1);
        let long_ago = today - 40 * 86_400_000;
        let records = [
            spent(today + 1_000, Some(1.25)),
            spent(today + 2_000, None),
            spent(yesterday + 1_000, Some(0.5)),
            spent(long_ago, Some(9.0)),
            // A clock-skewed record from the future is not today's spend.
            spent(now + 3_600_000, Some(100.0)),
        ];
        let summary = spend_summary(&records, now);
        assert_eq!(summary.today.requests, 2);
        assert_eq!(summary.today.tokens, 2_000);
        assert!((summary.today.cost_usd - 1.25).abs() < 1e-9);
        assert!(summary.today.partial(), "one request had no price");
        assert_eq!(summary.days[SPEND_DAYS - 1], summary.today);
        assert_eq!(summary.days[SPEND_DAYS - 2].requests, 1);
        assert!(summary.days.iter().map(|d| d.requests).sum::<u64>() == 3);
        // The week holds today and, unless today is Monday, yesterday.
        let monday = local_week_start(now) == today;
        assert_eq!(summary.week.requests, if monday { 2 } else { 3 });
    }

    #[test]
    fn prefs_round_trip_and_ignore_junk() {
        let prefs = Prefs {
            show_title: false,
            alerts: false,
            alert_threshold: 90,
        };
        assert_eq!(Prefs::from_value(&prefs.to_value()), prefs);
        // Missing fields keep their defaults; an unoffered threshold is ignored.
        let partial = Prefs::from_value(&serde_json::json!({"alertThreshold": 42}));
        assert_eq!(partial, Prefs::default());
    }
}
