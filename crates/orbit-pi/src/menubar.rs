//! The menu-bar usage panel's pure half: what the status item's title says,
//! where the panel opens under it, and how old the numbers are.
//!
//! The panel itself is a GPUI `PopUp` window (`app/menubar_ui.rs`) and the
//! status item is AppKit (`tray/macos.rs`); both read their geometry and text
//! from here so the decisions are testable without a window.

use orbit_rpc::QuotaReport;

use crate::quota::QuotaHeadline;
use crate::tray::PanelAnchor;

/// The panel's fixed width, in points.
pub const PANEL_W: f32 = 340.;
/// The tallest the panel grows before its provider list scrolls.
pub const PANEL_MAX_H: f32 = 560.;
/// Gap between the menu bar's bottom edge and the panel's top.
const GAP: f32 = 4.;
/// Closest the panel comes to a display edge.
const EDGE: f32 = 8.;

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
}
