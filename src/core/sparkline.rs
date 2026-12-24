//! Renders a list of numbers as a compact unicode block-character
//! sparkline, for text-based front-ends.

const BLOCKS: [char; 8] = ['▁', '▂', '▃', '▄', '▅', '▆', '▇', '█'];

pub fn render_sparkline(values: &[f64], low: f64, high: f64) -> String {
    let span = if high - low == 0.0 { 1.0 } else { high - low };
    values
        .iter()
        .map(|v| {
            let clamped = v.clamp(low, high);
            BLOCKS[((clamped - low) / span * (BLOCKS.len() - 1) as f64) as usize]
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn maps_range_onto_blocks_and_clamps() {
        assert_eq!(render_sparkline(&[], 0.0, 20.0), "");
        assert_eq!(render_sparkline(&[0.0, 20.0, 10.0], 0.0, 20.0), "▁█▄");
        assert_eq!(render_sparkline(&[-5.0, 99.0], 0.0, 20.0), "▁█");
    }
}
