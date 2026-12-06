//! Parser and evaluator for Alight Motion / Ultra Motion **scene / preset** files.
//!
//! A preset is an XML `<scene>` document containing layers (`<shape>`, `<text>`),
//! their transforms, fill, and a chain of `<effect>` instances whose parameters
//! are static values or `<kf>` keyframes. `src/effect.rs` handles the effect
//! *definitions*; this module turns a shared preset into a renderable frame.

use crate::effect::{Effect, Value};
use std::collections::HashMap;
use std::path::Path;

pub struct Scene {
    pub title: String,
    pub width: u32,
    pub height: u32,
    pub export_width: u32,
    pub export_height: u32,
    pub bgcolor: [f32; 4],
    pub total_ms: f32,
    pub fps: f32,
    pub layers: Vec<Layer>,
    pub media: Vec<Media>,
}

pub struct Media {
    pub uri: String,
    pub filename: String,
    pub sig: String,
}

pub struct Layer {
    pub id: String,
    pub label: String,
    pub start_ms: f32,
    pub end_ms: f32,
    pub is_text: bool,
    pub fill: Fill,
    /// (cx, cy, half_w, half_h) in layer-local pixels, centred on the origin.
    pub local_box: [f32; 4],
    pub location: Anim,
    pub scale: Anim,
    /// Enclosing `embedScene` transforms, outermost first.
    pub groups: Vec<GroupCtx>,
    pub shape: ShapeKind,
    pub opacity: Anim,
    pub effects: Vec<EffectInstance>,
}

/// One enclosing group / embedded scene. Its `center` is the nested scene's
/// midpoint, so `location` places that midpoint in the parent's coordinates.
#[derive(Clone)]
pub struct GroupCtx {
    pub start_ms: f32,
    pub end_ms: f32,
    pub location: Anim,
    pub scale: Anim,
    pub opacity: Anim,
    pub center: [f32; 2],
}

#[derive(Clone, Copy, PartialEq)]
pub enum ShapeKind {
    Rect,
    Circle,
    RoundRect,
    Plus,
    Other,
}

pub struct EffectInstance {
    pub id: String,
    pub props: Vec<(String, Anim)>,
}

pub enum Fill {
    None,
    Color([f32; 4]),
    Gradient([f32; 4], [f32; 4], [f32; 2], [f32; 2]),
    Media(String),
}

#[derive(Clone)]
pub enum Anim {
    Static(Value),
    Keys(Vec<Kf>),
}

#[derive(Clone)]
pub struct Kf {
    pub t: f32,
    pub v: Value,
    pub ease: Option<[f32; 4]>,
}

/// A layer resolved for one instant, ready for the GPU.
pub struct LayerDraw {
    pub rect: [f32; 4],
    pub opacity: f32,
    pub shape: ShapeKind,
    pub fill: Fill,
    pub effects: Vec<(String, Vec<Value>)>,
}

pub struct SceneFrame {
    pub width: u32,
    pub height: u32,
    pub bg: [f32; 4],
    pub time: f32,
    pub layers: Vec<LayerDraw>,
}

pub fn parse_file(path: &Path) -> Result<Scene, String> {
    let text = std::fs::read_to_string(path).map_err(|e| e.to_string())?;
    parse_str(&text)
}

pub fn parse_str(text: &str) -> Result<Scene, String> {
    let doc = roxmltree::Document::parse(text).map_err(|e| format!("xml: {e}"))?;
    let root = doc.root_element();
    if !root.has_tag_name("scene") {
        return Err("bukan file <scene> preset Alight Motion".into());
    }
    let num = |name: &str, default: f32| {
        root.attribute(name).and_then(|v| v.parse().ok()).unwrap_or(default)
    };
    let width = num("width", 1080.0).max(1.0);
    let height = num("height", 1080.0).max(1.0);
    let export_width = num("exportWidth", width).max(1.0);
    let export_height = num("exportHeight", height).max(1.0);

    let mut media = Vec::new();
    let mut layers = Vec::new();
    for node in root.children().filter(|n| n.is_element()) {
        match node.tag_name().name() {
            "media" => media.push(Media {
                uri: node.attribute("uri").unwrap_or_default().to_string(),
                filename: node.attribute("filename").unwrap_or_default().to_string(),
                sig: node.attribute("sig").unwrap_or_default().to_string(),
            }),
            "shape" | "text" => {
                if let Some(layer) = parse_layer(node, &[]) {
                    layers.push(layer);
                }
            }
            "embedScene" => collect_embed(node, &mut Vec::new(), &mut layers),
            _ => {}
        }
    }

    Ok(Scene {
        title: root.attribute("title").unwrap_or("Preset").to_string(),
        width: width as u32,
        height: height as u32,
        export_width: export_width as u32,
        export_height: export_height as u32,
        bgcolor: parse_color(root.attribute("bgcolor").unwrap_or("#FF000000")),
        total_ms: num("totalTime", 3000.0).max(1.0),
        fps: num("fps", 30.0).clamp(1.0, 240.0),
        layers,
        media,
    })
}

fn collect_embed(n: roxmltree::Node, groups: &mut Vec<GroupCtx>, out: &mut Vec<Layer>) {
    let Some(scene) = n.children().find(|c| c.has_tag_name("scene")) else {
        return;
    };
    let start = n.attribute("startTime").and_then(|v| v.parse().ok()).unwrap_or(0.0);
    let default_end = scene
        .attribute("totalTime")
        .and_then(|v| v.parse().ok())
        .unwrap_or(start + 1000.0);
    let end = n.attribute("endTime").and_then(|v| v.parse().ok()).unwrap_or(default_end);
    let (location, scale, opacity) = parse_transform(n, [0.0, 0.0], [1.0, 1.0]);
    let half = |name: &str| {
        scene
            .attribute(name)
            .and_then(|v| v.parse::<f32>().ok())
            .unwrap_or(0.0)
            * 0.5
    };
    groups.push(GroupCtx {
        start_ms: start,
        end_ms: end.max(start + 1.0),
        location,
        scale,
        opacity,
        center: [half("width"), half("height")],
    });
    for child in scene.children().filter(|c| c.is_element()) {
        match child.tag_name().name() {
            "shape" | "text" => {
                if let Some(l) = parse_layer(child, groups) {
                    out.push(l);
                }
            }
            "embedScene" => collect_embed(child, groups, out),
            _ => {}
        }
    }
    groups.pop();
}

fn parse_transform(n: roxmltree::Node, loc: [f32; 2], scl: [f32; 2]) -> (Anim, Anim, Anim) {
    let mut location = Anim::Static(Value::V2(loc));
    let mut scale = Anim::Static(Value::V2(scl));
    let mut opacity = Anim::Static(Value::F(1.0));
    if let Some(tf) = n.children().find(|c| c.has_tag_name("transform")) {
        if let Some(v) = tf.children().find(|c| c.has_tag_name("location")) {
            location = parse_anim(v, "vec2");
        }
        if let Some(v) = tf.children().find(|c| c.has_tag_name("scale")) {
            scale = parse_anim(v, "vec2");
        }
        if let Some(v) = tf.children().find(|c| c.has_tag_name("opacity")) {
            opacity = parse_anim(v, "float");
        }
    }
    (location, scale, opacity)
}

fn parse_layer(n: roxmltree::Node, groups: &[GroupCtx]) -> Option<Layer> {
    let start_ms = n.attribute("startTime").and_then(|v| v.parse().ok()).unwrap_or(0.0);
    let end_ms = n.attribute("endTime").and_then(|v| v.parse().ok()).unwrap_or(start_ms + 1000.0);
    let is_text = n.has_tag_name("text");
    let shape = match n.attribute("s").unwrap_or("") {
        ".rect" => ShapeKind::Rect,
        ".circle" => ShapeKind::Circle,
        ".roundrect" => ShapeKind::RoundRect,
        ".plus" => ShapeKind::Plus,
        _ => ShapeKind::Other,
    };

    let (location, scale, opacity) = parse_transform(n, [0.5, 0.5], [1.0, 1.0]);

    let fill = if let Some(g) = n.children().find(|c| c.has_tag_name("gradient")) {
        Fill::Gradient(
            parse_color(g.attribute("startColor").unwrap_or("#FF000000")),
            parse_color(g.attribute("endColor").unwrap_or("#FFFFFFFF")),
            parse_pair(g.attribute("start").unwrap_or("0,0")),
            parse_pair(g.attribute("end").unwrap_or("1,1")),
        )
    } else {
        match n.attribute("fillType").unwrap_or("none") {
            "media" => n
                .attribute("fillImage")
                .or_else(|| n.attribute("fillVideo"))
                .map(|u| Fill::Media(u.to_string()))
                .unwrap_or(Fill::None),
            "color" => Fill::Color(parse_color(
                n.children()
                    .find(|c| c.has_tag_name("fillColor"))
                    .and_then(|c| c.attribute("value"))
                    .unwrap_or("#FFFFFFFF"),
            )),
            _ => Fill::None,
        }
    };

    let local_box = if let Some(p) = n.children().find(|c| c.has_tag_name("path")) {
        p.attribute("d").map(path_box)
            .unwrap_or([0.0, 0.0, 100.0, 100.0])
    } else if let Some(size) = n.children().find(|c| {
        c.has_tag_name("property") && c.attribute("name") == Some("size")
    }) {
        let p = parse_pair(size.attribute("value").unwrap_or("200,200"));
        [0.0, 0.0, (p[0] * 0.5).max(1.0), (p[1] * 0.5).max(1.0)]
    } else {
        [0.0, 0.0, 100.0, 100.0]
    };

    let mut effects = Vec::new();
    for e in n.children().filter(|c| c.has_tag_name("effect")) {
        let Some(id) = e.attribute("id") else { continue };
        let mut props = Vec::new();
        for p in e.children().filter(|c| c.has_tag_name("property")) {
            let Some(name) = p.attribute("name") else { continue };
            let ty = p.attribute("type").unwrap_or("float");
            props.push((name.to_string(), parse_anim(p, ty)));
        }
        effects.push(EffectInstance {
            id: id.to_string(),
            props,
        });
    }

    Some(Layer {
        id: n.attribute("id").unwrap_or("?").to_string(),
        label: n.attribute("label").unwrap_or("").to_string(),
        start_ms,
        end_ms,
        is_text,
        fill,
        local_box,
        location,
        scale,
        groups: groups.to_vec(),
        shape,
        opacity,
        effects,
    })
}

impl Scene {
    /// Build the render list for time `t_ms`.
    pub fn frame_at(&self, t_ms: f32, effects: &HashMap<String, std::sync::Arc<Effect>>) -> SceneFrame {
        // Layer coordinates are in scene-canvas pixels. Fit the canvas into the
        // export frame uniformly and centre it (letterbox when aspects differ).
        let scene_w = self.width.max(1) as f32;
        let scene_h = self.height.max(1) as f32;
        let export_w = self.export_width.max(1) as f32;
        let export_h = self.export_height.max(1) as f32;
        let fit = (export_w / scene_w).min(export_h / scene_h);
        let ox = (export_w - scene_w * fit) * 0.5;
        let oy = (export_h - scene_h * fit) * 0.5;
        let mut layers = Vec::new();
        for l in &self.layers {
            let inside = l
                .groups
                .iter()
                .all(|g| t_ms >= g.start_ms && t_ms <= g.end_ms);
            if t_ms < l.start_ms || t_ms > l.end_ms || l.is_text || !inside {
                continue;
            }
            let local_t = (t_ms - l.start_ms) / (l.end_ms - l.start_ms).max(1.0);

            // Compose the enclosing group transforms (screen = loc * s + o).
            let mut s = [1.0f32, 1.0];
            let mut o = [0.0f32, 0.0];
            let mut opacity = f32_of(eval(&l.opacity, local_t)).clamp(0.0, 1.0);
            for g in &l.groups {
                let gt = ((t_ms - g.start_ms) / (g.end_ms - g.start_ms).max(1.0)).clamp(0.0, 1.0);
                let gloc = vec2_of(eval(&g.location, gt)).unwrap_or([0.0, 0.0]);
                let gs = vec2_of(eval(&g.scale, gt)).unwrap_or([1.0, 1.0]);
                opacity *= f32_of(eval(&g.opacity, gt)).clamp(0.0, 1.0);
                let placed = [gloc[0] * s[0] + o[0], gloc[1] * s[1] + o[1]];
                s = [s[0] * gs[0], s[1] * gs[1]];
                o = [
                    placed[0] - g.center[0] * s[0],
                    placed[1] - g.center[1] * s[1],
                ];
            }

            let loc = vec2_of(eval(&l.location, local_t)).unwrap_or([self.width as f32 * 0.5, self.height as f32 * 0.5]);
            let loc = [loc[0] * s[0] + o[0], loc[1] * s[1] + o[1]];
            let scl = vec2_of(eval(&l.scale, local_t)).unwrap_or([1.0, 1.0]);
            let scl = [scl[0] * s[0], scl[1] * s[1]];
            let [lcx, lcy, lhw, lhh] = l.local_box;
            let half_w = (lhw * scl[0]).abs().max(1.0);
            let half_h = (lhh * scl[1]).abs().max(1.0);
            let cx = loc[0] + lcx * scl[0];
            let cy = loc[1] + lcy * scl[1];

            let mut chain = Vec::new();
            for inst in &l.effects {
                let Some(def) = effects.get(&inst.id) else { continue };
                let values = def
                    .params
                    .iter()
                    .map(|p| {
                        inst.props
                            .iter()
                            .find(|(name, _)| *name == p.id)
                            .map(|(_, a)| eval(a, local_t))
                            .unwrap_or(p.value)
                    })
                    .collect::<Vec<_>>();
                chain.push((inst.id.clone(), values));
            }

            layers.push(LayerDraw {
                rect: [ox + cx * fit, oy + cy * fit, half_w * fit, half_h * fit],
                opacity,
                shape: l.shape,
                fill: clone_fill(&l.fill),
                effects: chain,
            });
        }
        SceneFrame {
            width: self.export_width,
            height: self.export_height,
            bg: self.bgcolor,
            time: t_ms / 1000.0,
            layers,
        }
    }
}

fn clone_fill(f: &Fill) -> Fill {
    match f {
        Fill::None => Fill::None,
        Fill::Color(c) => Fill::Color(*c),
        Fill::Gradient(a, b, s, e) => Fill::Gradient(*a, *b, *s, *e),
        Fill::Media(u) => Fill::Media(u.clone()),
    }
}

fn parse_anim(n: roxmltree::Node, ty: &str) -> Anim {
    let keys: Vec<Kf> = n
        .children()
        .filter(|c| c.has_tag_name("kf"))
        .filter_map(|k| {
            let t = k.attribute("t")?.parse().ok()?;
            let v = parse_value(k.attribute("v")?, ty)?;
            let ease = k.attribute("e").map(parse_ease);
            Some(Kf { t, v, ease })
        })
        .collect();
    if keys.is_empty() {
        Anim::Static(parse_value(n.attribute("value").unwrap_or("0"), ty).unwrap_or(Value::F(0.0)))
    } else {
        let mut keys = keys;
        keys.sort_by(|a, b| a.t.total_cmp(&b.t));
        Anim::Keys(keys)
    }
}

fn parse_ease(raw: &str) -> [f32; 4] {
    let mut out = [0.0, 0.0, 1.0, 1.0];
    let nums = raw
        .trim_start_matches("cubicBezier")
        .split_whitespace()
        .filter_map(|v| v.parse().ok());
    for (i, v) in nums.take(4).enumerate() {
        out[i] = v;
    }
    out
}

fn parse_value(raw: &str, ty: &str) -> Option<Value> {
    match ty {
        "int" => raw.trim().parse::<f32>().ok().map(|v| Value::I(v as i32)),
        "bool" => Some(Value::B(raw.trim() == "true" || raw.trim() == "1")),
        "vec2" => Some(Value::V2(parse_pair(raw))),
        "vec3" => {
            let mut v = [0.0; 3];
            for (i, p) in raw.split(',').take(3).enumerate() {
                v[i] = p.trim().parse().unwrap_or(0.0);
            }
            Some(Value::V3(v))
        }
        "color" => Some(Value::V4(parse_color(raw))),
        "quat" => {
            let mut v = [0.0, 0.0, 0.0, 1.0];
            for (i, p) in raw.split(',').take(4).enumerate() {
                v[i] = p.trim().parse().unwrap_or(0.0);
            }
            Some(Value::V4(v))
        }
        _ => raw.trim().parse::<f32>().ok().map(Value::F),
    }
}

fn parse_pair(raw: &str) -> [f32; 2] {
    let mut out = [0.0; 2];
    for (i, p) in raw.split(',').take(2).enumerate() {
        out[i] = p.trim().parse().unwrap_or(0.0);
    }
    out
}

fn parse_color(raw: &str) -> [f32; 4] {
    let h = raw.trim().trim_start_matches('#');
    let v = u32::from_str_radix(h, 16).unwrap_or(0xffff_ffff);
    let (r, g, b, a) = if h.len() == 8 {
        (
            ((v >> 16) & 0xff) as u8,
            ((v >> 8) & 0xff) as u8,
            (v & 0xff) as u8,
            ((v >> 24) & 0xff) as u8,
        )
    } else {
        (((v >> 16) & 0xff) as u8, ((v >> 8) & 0xff) as u8, (v & 0xff) as u8, 255)
    };
    [r as f32 / 255.0, g as f32 / 255.0, b as f32 / 255.0, a as f32 / 255.0]
}

fn path_box(d: &str) -> [f32; 4] {
    let nums: Vec<f32> = d
        .split(|c: char| !(c.is_ascii_digit() || c == '.' || c == '-'))
        .filter_map(|s| s.parse().ok())
        .collect();
    let mut min = [f32::MAX, f32::MAX];
    let mut max = [f32::MIN, f32::MIN];
    for (i, v) in nums.iter().enumerate() {
        let axis = i % 2;
        min[axis] = min[axis].min(*v);
        max[axis] = max[axis].max(*v);
    }
    if min[0] > max[0] {
        return [0.0, 0.0, 100.0, 100.0];
    }
    let cx = (min[0] + max[0]) * 0.5;
    let cy = (min[1] + max[1]) * 0.5;
    [cx, cy, (max[0] - min[0]).max(1.0) * 0.5, (max[1] - min[1]).max(1.0) * 0.5]
}

fn eval(a: &Anim, t: f32) -> Value {
    match a {
        Anim::Static(v) => *v,
        Anim::Keys(keys) => {
            if keys.is_empty() {
                return Value::F(0.0);
            }
            if t <= keys[0].t {
                return keys[0].v;
            }
            if t >= keys[keys.len() - 1].t {
                return keys[keys.len() - 1].v;
            }
            let i = keys.iter().position(|k| k.t > t).unwrap_or(keys.len() - 1);
            let a = &keys[i - 1];
            let b = &keys[i];
            let span = (b.t - a.t).max(1e-6);
            let mut f = (t - a.t) / span;
            // In AM XML the `e` attribute on a keyframe describes the curve of
            // the segment arriving at that keyframe (the later key).
            if let Some(e) = b.ease {
                f = bezier_y(f, e);
            }
            lerp(a.v, b.v, f)
        }
    }
}

fn lerp(a: Value, b: Value, f: f32) -> Value {
    let mix = |x: f32, y: f32| x + (y - x) * f;
    match (a, b) {
        (Value::F(x), Value::F(y)) => Value::F(mix(x, y)),
        (Value::I(x), Value::I(y)) => Value::I(if f < 0.5 { x } else { y }),
        (Value::B(x), _) => Value::B(x),
        (Value::V2(x), Value::V2(y)) => Value::V2([mix(x[0], y[0]), mix(x[1], y[1])]),
        (Value::V3(x), Value::V3(y)) => {
            Value::V3([mix(x[0], y[0]), mix(x[1], y[1]), mix(x[2], y[2])])
        }
        (Value::V4(x), Value::V4(y)) => Value::V4([
            mix(x[0], y[0]),
            mix(x[1], y[1]),
            mix(x[2], y[2]),
            mix(x[3], y[3]),
        ]),
        (other, _) => other,
    }
}

fn vec2_of(v: Value) -> Option<[f32; 2]> {
    match v {
        Value::V2(v) => Some(v),
        Value::F(f) => Some([f, f]),
        _ => None,
    }
}

fn f32_of(v: Value) -> f32 {
    match v {
        Value::F(f) => f,
        Value::I(i) => i as f32,
        _ => 1.0,
    }
}

/// Solve a CSS-style cubic-bezier(x1,y1,x2,y2) easing for y at time fraction x.
fn bezier_y(x: f32, e: [f32; 4]) -> f32 {
    let cx = 3.0 * e[0];
    let bx = 3.0 * (e[2] - e[0]) - cx;
    let ax = 1.0 - cx - bx;
    let cy = 3.0 * e[1];
    let by = 3.0 * (e[3] - e[1]) - cy;
    let ay = 1.0 - cy - by;
    let sample_x = |t: f32| ((ax * t + bx) * t + cx) * t;
    let sample_y = |t: f32| ((ay * t + by) * t + cy) * t;
    let mut lo = 0.0;
    let mut hi = 1.0;
    for _ in 0..20 {
        let mid = (lo + hi) * 0.5;
        if sample_x(mid) < x {
            lo = mid;
        } else {
            hi = mid;
        }
    }
    sample_y((lo + hi) * 0.5)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn assets() -> std::path::PathBuf {
        std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("assets")
            .join("effects")
            .join("presets")
    }

    #[test]
    fn parses_every_shipped_preset() {
        let mut n = 0;
        for entry in std::fs::read_dir(assets()).expect("presets").flatten() {
            let path = entry.path();
            if path.extension().and_then(|e| e.to_str()) != Some("xml") {
                continue;
            }
            let scene = parse_file(&path).unwrap_or_else(|e| panic!("{}: {e}", path.display()));
            assert!(scene.width > 0 && scene.height > 0);
            n += 1;
        }
        assert!(n >= 13, "expected the shipped presets, found {n}");
    }

    #[test]
    fn easing_is_monotonic() {
        let e = [0.4, 0.0, 1.0, 1.0];
        let mut last = 0.0;
        for i in 0..=20 {
            let y = bezier_y(i as f32 / 20.0, e);
            assert!(y >= last - 1e-4, "easing went backwards at {i}");
            last = y;
        }
    }
}
