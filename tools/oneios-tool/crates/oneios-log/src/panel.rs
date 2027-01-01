//! The `; panel: ...` end of xnuhost's `ikernel: scanout: N frames flipped ... in 10 s` line
//! (runtime/xnuhost/src/ikernel_host/panel_pace.rs): what the panel finished, in its own refreshes.

/// One ten-second window.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Window {
    pub intervals: u64,
    pub missed: u64,
    pub longest_run: u64,
    pub p95_ms: f64,
    pub p99_ms: f64,
    pub late_starts: u64,
    pub starts: u64,
}

/// None for another line, and for one of a runtime or panel without the fences' times.
pub fn window(line: &str) -> Option<Window> {
    let (_, text) = line.split_once("ikernel: scanout: ")?.1.split_once("; panel: ")?;
    let mut fields = text.split(", ");
    let mut next = |end: &str| fields.next()?.strip_suffix(end);
    let count = |s: Option<&str>| s?.parse::<u64>().ok();
    let ms = |s: Option<&str>, name: &str| s?.strip_prefix(name)?.parse::<f64>().ok().filter(|v| v.is_finite());
    let (intervals, missed, longest_run) = (count(next(" intervals"))?, count(next(" missed"))?, next(" in a row"));
    let (p95_ms, p99_ms) = (ms(next(" ms"), "p95 ")?, ms(next(" ms"), "p99 ")?);
    let (late, starts) = next(" late after a pause")?.split_once(" of ")?;
    Some(Window {
        intervals,
        missed,
        longest_run: count(longest_run)?,
        p95_ms,
        p99_ms,
        late_starts: count(Some(late))?,
        starts: count(Some(starts))?,
    })
}

/// The windows of `lines` as one line of text. The percentiles are each window's own, so the middle and the worst of
/// them are given, not one for all.
pub fn summary<'a>(lines: impl Iterator<Item = &'a str>) -> Option<String> {
    let all: Vec<Window> = lines.filter_map(window).collect();
    if all.is_empty() {
        return None;
    }
    let sum = |f: fn(&Window) -> u64| all.iter().map(f).sum::<u64>();
    let (intervals, missed, starts, late) =
        (sum(|w| w.intervals), sum(|w| w.missed), sum(|w| w.starts), sum(|w| w.late_starts));
    let percentile = |f: fn(&Window) -> f64| {
        let mut v: Vec<f64> = all.iter().map(f).collect();
        v.sort_by(f64::total_cmp);
        (v[(v.len() - 1) / 2], v[v.len() - 1])
    };
    let ((p95, p95_worst), (p99, p99_worst)) = (percentile(|w| w.p95_ms), percentile(|w| w.p99_ms));
    let share = |n: u64, of: u64| if of == 0 { 0.0 } else { 100.0 * n as f64 / of as f64 };
    Some(format!(
        "panel: {missed} missed refreshes in {intervals} intervals ({:.1}%), longest run {}, p95 {p95:.2} ms (worst \
         {p95_worst:.2}), p99 {p99:.2} ms (worst {p99_worst:.2}), after a pause {late} of {starts} late ({:.1}%); \
         {} window(s) of 10 s",
        share(missed, intervals),
        all.iter().map(|w| w.longest_run).max().unwrap_or_default(),
        share(late, starts),
        all.len()
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    const LINE: &str = "ikernel: scanout: 1060 frames flipped (0 skipped, 0 dropped, 0 ebusy) in 10 s; panel: 100 intervals, 4 missed, 3 in a row, p95 8.32 ms, p99 16.65 ms, 1 of 15 late after a pause";

    #[test]
    fn windows_add_up_and_old_lines_have_none() {
        let worse = LINE.replace("4 missed, 3 in", "6 missed, 5 in").replace("16.65", "24.97");
        assert_eq!(
            summary([LINE, "other", LINE, &worse].into_iter()).unwrap(),
            "panel: 14 missed refreshes in 300 intervals (4.7%), longest run 5, p95 8.32 ms (worst 8.32), p99 16.65 ms \
             (worst 24.97), after a pause 3 of 45 late (6.7%); 3 window(s) of 10 s"
        );
        assert_eq!(summary([LINE.split_once(';').unwrap().0].into_iter()), None);
        assert!(!crate::summary::problem(LINE));
        assert_eq!(window(&LINE.replace("100 intervals", "x intervals")), None);
    }
}
