//! Latency and size summaries with the reference benchmark's semantics:
//! p50 is Python's `statistics.median` (mean of the two middle values for an
//! even count) and p95 is its `_percentile` (nearest rank, `round` half to
//! even, on `(n - 1) * f`).

use serde_json::{Value, json};

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Summary {
    pub count: usize,
    pub p50: f64,
    pub p95: f64,
    pub max: f64,
}

impl Summary {
    pub fn of(values: &[f64]) -> Self {
        let mut ordered = values.to_vec();
        ordered.sort_by(f64::total_cmp);
        Self {
            count: ordered.len(),
            p50: median(&ordered),
            p95: percentile(&ordered, 0.95),
            max: ordered.last().copied().unwrap_or(0.0),
        }
    }

    pub fn to_json(self) -> Value {
        if self.count == 0 {
            return json!({ "count": 0 });
        }
        json!({ "count": self.count, "p50": self.p50, "p95": self.p95, "max": self.max })
    }
}

fn median(ordered: &[f64]) -> f64 {
    let n = ordered.len();
    match n {
        0 => 0.0,
        _ if n % 2 == 1 => ordered[n / 2],
        _ => f64::midpoint(ordered[n / 2 - 1], ordered[n / 2]),
    }
}

/// `ordered[min(n - 1, round((n - 1) * fraction))]`; Python's `round` rounds
/// half to even.
#[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
fn percentile(ordered: &[f64], fraction: f64) -> f64 {
    let Some(last) = ordered.len().checked_sub(1) else {
        return 0.0;
    };
    #[allow(clippy::cast_precision_loss)]
    let rank = ((last as f64) * fraction).round_ties_even() as usize;
    ordered[rank.min(last)]
}

/// `part / whole`, or 0 for an empty whole.
#[allow(clippy::cast_precision_loss)]
pub fn rate(part: usize, whole: usize) -> f64 {
    if whole == 0 {
        0.0
    } else {
        part as f64 / whole as f64
    }
}

#[cfg(test)]
mod tests {
    use super::{Summary, rate};

    #[test]
    fn median_and_percentile_follow_python() {
        // statistics.median([4, 1, 3, 2]) == 2.5;
        // _percentile([1, 2, 3, 4], 0.95): round(2.85) == 3 -> 4.
        let s = Summary::of(&[4.0, 1.0, 3.0, 2.0]);
        assert!((s.p50 - 2.5).abs() < f64::EPSILON);
        assert!((s.p95 - 4.0).abs() < f64::EPSILON);
        // 11 values: round(9.5) is 10 under half-to-even, the 11th value.
        let values: Vec<f64> = (0..11).map(f64::from).collect();
        assert!((Summary::of(&values).p95 - 10.0).abs() < f64::EPSILON);
        // 31 values: round(28.5) is 28 under half-to-even (not 29).
        let values: Vec<f64> = (0..31).map(f64::from).collect();
        assert!((Summary::of(&values).p95 - 28.0).abs() < f64::EPSILON);
        assert!((Summary::of(&[7.0]).p50 - 7.0).abs() < f64::EPSILON);
    }

    #[test]
    fn empty_inputs_are_explicit() {
        assert_eq!(Summary::of(&[]).to_json()["count"], 0);
        assert!(Summary::of(&[]).to_json().get("p50").is_none());
        assert!(rate(0, 0).abs() < f64::EPSILON);
        assert!((rate(3, 4) - 0.75).abs() < f64::EPSILON);
    }
}
