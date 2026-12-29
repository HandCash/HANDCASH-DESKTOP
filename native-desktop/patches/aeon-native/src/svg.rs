//! Small, resource-free SVG icon projection. No scripts, links, images or fonts.
use crate::{
    css::values,
    style::Color,
    types::{NodeData, NodeId, Rect},
};
use kurbo::{Affine, BezPath, Circle, Ellipse, Line, Rect as KRect, RoundedRect, Shape, Stroke};
use peniko::Fill;
use vello::Scene;

#[derive(Clone, Copy)]
struct Paint {
    fill: Option<Color>,
    stroke: Option<Color>,
    color: Color,
    width: f64,
    opacity: f32,
    fill_opacity: f32,
    stroke_opacity: f32,
    even_odd: bool,
    cap: kurbo::Cap,
    join: kurbo::Join,
}

fn number(node: &NodeData, name: &str, default: f64) -> f64 {
    node.attr(name).and_then(|s| s.parse::<f64>().ok())
        .filter(|n| n.is_finite()).unwrap_or(default)
}
fn numbers(raw: &str) -> Option<Vec<f64>> {
    raw.split(|c: char| c.is_ascii_whitespace() || c == ',')
        .filter(|s| !s.is_empty()).map(|s| s.parse::<f64>().ok().filter(|n| n.is_finite())).collect()
}
fn attr<'a>(node: &'a NodeData, name: &str) -> Option<&'a str> {
    node.attr(name).or_else(|| {
        let snake = name.replace('-', "_");
        node.attrs.get(&snake).map(String::as_str)
    })
}
fn tint(color: Color, opacity: f32) -> peniko::Color {
    peniko::Color::from_rgba8(color.r, color.g, color.b, (color.a as f32 * opacity.clamp(0., 1.)) as u8)
}

pub(crate) fn paint(
    scene: &mut Scene, nodes: &[Option<NodeData>], root: NodeId, rect: Rect,
    color: Color, opacity: f32,
) {
    let Some(node) = nodes.get(root.0).and_then(Option::as_ref) else { return };
    if rect.width <= 0. || rect.height <= 0. { return; }
    let view = node.attr("viewBox").or_else(|| node.attr("viewbox"))
        .and_then(numbers).filter(|v| v.len() == 4 && v[2] > 0. && v[3] > 0.)
        .unwrap_or_else(|| vec![0., 0., rect.width as f64, rect.height as f64]);
    // Default preserveAspectRatio="xMidYMid meet".
    let scale = (rect.width as f64 / view[2]).min(rect.height as f64 / view[3]);
    let transform = Affine::translate((
        rect.x as f64 + (rect.width as f64 - view[2] * scale) / 2.,
        rect.y as f64 + (rect.height as f64 - view[3] * scale) / 2.,
    )) * Affine::scale(scale) * Affine::translate((-view[0], -view[1]));
    let paint = Paint { fill: Some(Color::BLACK), stroke: None, color, width: 1.,
        opacity, fill_opacity: 1., stroke_opacity: 1., even_odd: false,
        cap: kurbo::Cap::Butt, join: kurbo::Join::Miter };
    scene.push_clip_layer(Affine::IDENTITY, &KRect::new(rect.x as f64, rect.y as f64,
        (rect.x + rect.width) as f64, (rect.y + rect.height) as f64));
    walk(scene, nodes, root, paint, transform, true);
    scene.pop_layer();
}

fn walk(scene: &mut Scene, nodes: &[Option<NodeData>], id: NodeId,
    mut paint: Paint, transform: Affine, root: bool) {
    let Some(node) = nodes.get(id.0).and_then(Option::as_ref) else { return };
    let tag = node.tag().unwrap_or("");
    if !matches!(tag, "svg" | "g" | "path" | "rect" | "circle" | "ellipse" | "line" | "polygon" | "polyline") {
        return;
    }
    if let Some(raw) = attr(node, "color") {
        paint.color = values::color(raw, paint.color).unwrap_or(paint.color);
    }
    for (name, target) in [("fill", &mut paint.fill), ("stroke", &mut paint.stroke)] {
        if let Some(raw) = attr(node, name) {
            if raw == "none" { *target = None; }
            else if let Some(color) = values::color(raw, paint.color) { *target = Some(color); }
        }
    }
    paint.width = number(node, "stroke-width", paint.width).max(0.);
    if let Some(raw) = attr(node, "stroke-width") {
        paint.width = raw.parse::<f64>().ok().filter(|v| v.is_finite()).unwrap_or(paint.width).max(0.);
    }
    if !root { paint.opacity *= number(node, "opacity", 1.).clamp(0., 1.) as f32; }
    paint.fill_opacity = number(node, "fill-opacity", paint.fill_opacity as f64).clamp(0., 1.) as f32;
    paint.stroke_opacity = number(node, "stroke-opacity", paint.stroke_opacity as f64).clamp(0., 1.) as f32;
    if let Some(rule) = attr(node, "fill-rule") { paint.even_odd = rule == "evenodd"; }
    if let Some(cap) = attr(node, "stroke-linecap") {
        paint.cap = match cap { "round" => kurbo::Cap::Round, "square" => kurbo::Cap::Square, _ => kurbo::Cap::Butt };
    }
    if let Some(join) = attr(node, "stroke-linejoin") {
        paint.join = match join { "round" => kurbo::Join::Round, "bevel" => kurbo::Join::Bevel, _ => kurbo::Join::Miter };
    }
    let path = match tag {
        "path" => node.attr("d").and_then(|d| BezPath::from_svg(d).ok()),
        "rect" => {
            let x = number(node, "x", 0.);
            let y = number(node, "y", 0.);
            let w = number(node, "width", 0.).max(0.);
            let h = number(node, "height", 0.).max(0.);
            let radius = number(node, "rx", number(node, "ry", 0.)).max(0.).min(w.min(h) / 2.);
            Some(RoundedRect::new(x, y, x+w, y+h, radius).to_path(0.1))
        }
        "circle" => Some(Circle::new((number(node, "cx", 0.), number(node, "cy", 0.)), number(node, "r", 0.).max(0.)).to_path(0.1)),
        "ellipse" => Some(Ellipse::new((number(node, "cx", 0.), number(node, "cy", 0.)),
            (number(node, "rx", 0.).max(0.), number(node, "ry", 0.).max(0.)), 0.).to_path(0.1)),
        "line" => Some(Line::new((number(node, "x1", 0.), number(node, "y1", 0.)),
            (number(node, "x2", 0.), number(node, "y2", 0.))).to_path(0.1)),
        "polygon" | "polyline" => node.attr("points").and_then(numbers).and_then(|points| {
            if points.len() < 4 || points.len() % 2 != 0 { return None; }
            let mut path = BezPath::new();
            path.move_to((points[0], points[1]));
            for point in points[2..].chunks_exact(2) { path.line_to((point[0], point[1])); }
            if tag == "polygon" { path.close_path(); }
            Some(path)
        }),
        _ => None,
    };
    if let Some(path) = path {
        if let Some(color) = paint.fill.filter(|_| tag != "line") {
            scene.fill(if paint.even_odd { Fill::EvenOdd } else { Fill::NonZero },
                transform, tint(color, paint.opacity * paint.fill_opacity), None, &path);
        }
        if let Some(color) = paint.stroke.filter(|_| paint.width > 0.) {
            let stroke = Stroke::new(paint.width).with_caps(paint.cap).with_join(paint.join);
            scene.stroke(&stroke, transform, tint(color, paint.opacity * paint.stroke_opacity), None, &path);
        }
    }
    for child in &node.children { walk(scene, nodes, *child, paint, transform, false); }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::types::NodeKind;

    #[test]
    fn malformed_paths_and_resource_nodes_do_not_draw() {
        let mut root = NodeData::new(NodeId(0), NodeKind::Element { tag: "svg".into() });
        root.attrs.insert("viewBox".into(), "0 0 24 24".into());
        root.attrs.insert("fill".into(), "currentColor".into());
        root.children = vec![NodeId(1), NodeId(2)];
        let mut path = NodeData::new(NodeId(1), NodeKind::Element { tag: "path".into() });
        path.attrs.insert("d".into(), "not a path".into());
        let mut resource = NodeData::new(NodeId(2), NodeKind::Element { tag: "image".into() });
        resource.attrs.insert("href".into(), "https://example.invalid/never-fetch".into());
        let mut nodes = vec![Some(root), Some(path), Some(resource)];
        let mut scene = Scene::new();
        paint(&mut scene, &nodes, NodeId(0), Rect::new(0., 0., 22., 22.), Color::WHITE, 1.);
        let empty = scene.encoding().draw_tags.len();
        nodes[1].as_mut().unwrap().attrs.insert("d".into(), "M2 2L22 2L12 22Z".into());
        scene.reset();
        paint(&mut scene, &nodes, NodeId(0), Rect::new(0., 0., 22., 22.), Color::WHITE, 1.);
        assert_eq!(scene.encoding().draw_tags.len(), empty + 1, "a valid icon path must add exactly one fill");
    }
}
