//! Small reusable widgets.

use eframe::egui::{Pos2, Sense, Shape, Stroke, Ui, Vec2};

use super::theme;

/// Tiny inline line graph of recent TPS values, scaled in 20-TPS increments.
/// No charting dependency, just a polyline. Same idea (and size) as the Qt one.
pub fn tps_graph(ui: &mut Ui, values: &[f64]) {
    let (response, painter) = ui.allocate_painter(Vec2::new(140.0, 24.0), Sense::hover());
    let rect = response.rect;
    painter.rect_filled(rect, 0.0, theme::LOG_BG);
    if values.len() < 2 {
        return;
    }
    let low = 0.0f64;
    let max = values.iter().copied().fold(20.0_f64, f64::max);
    let high = (max / 20.0).ceil() * 20.0;
    let step = rect.width() / (values.len() - 1) as f32;
    let points: Vec<Pos2> = values
        .iter()
        .enumerate()
        .map(|(i, v)| {
            let clamped = v.clamp(low, high);
            let y = rect.bottom() - ((clamped - low) / (high - low)) as f32 * rect.height();
            Pos2::new(rect.left() + i as f32 * step, y)
        })
        .collect();
    painter.add(Shape::line(points, Stroke::new(1.5_f32, theme::OK)));
}
