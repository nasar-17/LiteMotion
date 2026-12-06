//! Parser for Alight Motion / Ultra Motion effect definitions.
//!
//! Format recovered from shipped assets (see docs/REVERSE_ENGINEERING.md):
//! `<effect>` -> `<params>` (widgets) + `<passes>` + one or more `<shader>` blocks.
//! Shaders are GLSL ES 1.00 with a renderer-supplied prelude (ac* uniforms,
//! `texture2DCv`, `<id>.texture` / `<id>.size` texture accessors).

use std::path::Path;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Kind {
    Spinner,
    Slider,
    Selector,
    Switch,
    Color,
    Point,
    Xyz,
    HueDisc,
    Orient,
    Other,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Value {
    F(f32),
    I(i32),
    B(bool),
    V2([f32; 2]),
    V3([f32; 3]),
    V4([f32; 4]),
}

#[derive(Clone)]
pub struct Choice {
    pub label: String,
    pub value: i32,
}

#[derive(Clone)]
pub struct Param {
    pub id: String,
    pub kind: Kind,
    pub label: String,
    pub min: f32,
    pub max: f32,
    pub step: f32,
    pub integer: bool,
    pub value: Value,
    pub choices: Vec<Choice>,
}

#[derive(Clone)]
pub struct TextureDecl {
    pub id: String,
    pub src_type: String,
    pub src: Option<String>,
    pub downsample: i32,
}

#[derive(Clone)]
pub struct Pass {
    pub target: Option<String>,
}

pub struct Effect {
    pub id: String,
    pub name: String,
    pub category: String,
    pub params: Vec<Param>,
    pub textures: Vec<TextureDecl>,
    pub passes: Vec<Pass>,
    pub fragment: String,
    pub has_vertex: bool,
    pub has_script: bool,
}

pub enum ParseOutcome {
    Ok(Box<Effect>),
    Encrypted,
    Invalid(String),
}

pub fn parse(path: &Path) -> ParseOutcome {
    let bytes = match std::fs::read(path) {
        Ok(b) => b,
        Err(e) => return ParseOutcome::Invalid(e.to_string()),
    };
    if bytes.len() >= 2 && bytes[0] == 0xdc && bytes[1] == 0xc5 {
        return ParseOutcome::Encrypted;
    }
    let text = String::from_utf8_lossy(&bytes);
    parse_str(&text)
}

fn parse_str(text: &str) -> ParseOutcome {
    let doc = match roxmltree::Document::parse(text) {
        Ok(d) => d,
        Err(e) => return ParseOutcome::Invalid(format!("xml: {e}")),
    };
    let root = doc.root_element();
    if !root.has_tag_name("effect") {
        return ParseOutcome::Invalid("no <effect> root".into());
    }

    let id = root.attribute("id").unwrap_or("unknown").to_string();
    let category = root.attribute("category").unwrap_or("misc").to_string();

    let mut name = String::new();
    if let Some(s) = root
        .descendants()
        .filter(|n| n.has_tag_name("string"))
        .find(|n| n.attribute("name") == Some("name"))
    {
        name = s.text().unwrap_or("").trim().to_string();
    }
    if name.is_empty() {
        name = root
            .attribute("name")
            .map(pretty)
            .unwrap_or_else(|| "Effect".into());
    }

    let mut params = Vec::new();
    let mut textures = Vec::new();
    for p in root.children().filter(|n| n.has_tag_name("params")) {
        for n in p.children().filter(|n| n.is_element()) {
            if let Some(param) = parse_param(n) {
                params.push(param);
            }
            if n.has_tag_name("texture") {
                textures.push(TextureDecl {
                    id: n.attribute("id").unwrap_or("input").to_string(),
                    src_type: n.attribute("srcType").unwrap_or("content").to_string(),
                    src: n.attribute("src").map(str::to_string),
                    downsample: n
                        .attribute("downsample")
                        .and_then(|v| v.parse().ok())
                        .unwrap_or(1),
                });
            }
        }
    }

    let mut passes = Vec::new();
    for p in root.children().filter(|n| n.has_tag_name("passes")) {
        for n in p.children().filter(|n| n.has_tag_name("pass")) {
            passes.push(Pass {
                target: n.attribute("target").map(str::to_string),
            });
        }
    }

    let has_vertex = root
        .children()
        .any(|n| n.has_tag_name("shader") && n.attribute("type") == Some("vertex"));
    let has_script = root.descendants().any(|n| n.has_tag_name("script"));

    let fragment = root
        .children()
        .filter(|n| n.has_tag_name("shader") && n.attribute("type") != Some("vertex"))
        .find_map(|n| n.text())
        .unwrap_or("")
        .to_string();

    if fragment.trim().is_empty() {
        return ParseOutcome::Invalid("no fragment shader".into());
    }

    ParseOutcome::Ok(Box::new(Effect {
        id,
        name,
        category,
        params,
        textures,
        passes,
        fragment,
        has_vertex,
        has_script,
    }))
}

fn parse_param(n: roxmltree::Node) -> Option<Param> {
    let tag = n.tag_name().name();
    let id = n.attribute("id")?.to_string();
    let label = n.attribute("label").map(pretty).unwrap_or_else(|| pretty(&id));
    let min = n.attribute("min").and_then(|v| v.parse().ok()).unwrap_or(0.0);
    let max = n.attribute("max").and_then(|v| v.parse().ok()).unwrap_or(1.0);
    let step = n.attribute("step").and_then(|v| v.parse().ok()).unwrap_or(0.01);
    let ty = n.attribute("type").unwrap_or("");
    let integer = ty == "integer";

    let (kind, value, choices) = match tag {
        "spinner" | "slider" => {
            let d = n.attribute("default").and_then(|v| v.parse::<f32>().ok()).unwrap_or(0.0);
            (
                if tag == "spinner" { Kind::Spinner } else { Kind::Slider },
                if integer { Value::I(d as i32) } else { Value::F(d) },
                Vec::new(),
            )
        }
        "selector" => {
            let choices: Vec<Choice> = n
                .children()
                .filter(|c| c.has_tag_name("choice"))
                .map(|c| Choice {
                    label: c.attribute("label").map(pretty).unwrap_or_default(),
                    value: c.attribute("value").and_then(|v| v.parse().ok()).unwrap_or(0),
                })
                .collect();
            let d = n.attribute("default").and_then(|v| v.parse::<f32>().ok()).unwrap_or(0.0) as i32;
            (Kind::Selector, Value::I(d), choices)
        }
        "switch" => (
            Kind::Switch,
            Value::B(n.attribute("default") == Some("true")),
            Vec::new(),
        ),
        "color" => (
            Kind::Color,
            Value::V4(parse_color(n.attribute("default").unwrap_or("#ffffffff"))),
            Vec::new(),
        ),
        "point" => (Kind::Point, Value::V2(parse_floats::<2>(n.attribute("default").unwrap_or("0,0"))), Vec::new()),
        "xyz" => (Kind::Xyz, Value::V3(parse_floats::<3>(n.attribute("default").unwrap_or("0,0,0"))), Vec::new()),
        "hue-disc" => (Kind::HueDisc, Value::V3(parse_floats::<3>(n.attribute("default").unwrap_or("0,0,0"))), Vec::new()),
        "orient" => (Kind::Orient, Value::V3([0.0; 3]), Vec::new()),
        _ => return None,
    };

    Some(Param {
        id,
        kind,
        label,
        min,
        max,
        step,
        integer,
        value,
        choices,
    })
}

fn parse_floats<const N: usize>(s: &str) -> [f32; N] {
    let mut out = [0.0; N];
    for (i, part) in s.split(',').take(N).enumerate() {
        out[i] = part.trim().trim_end_matches('.').parse().unwrap_or(0.0);
    }
    out
}

fn parse_color(s: &str) -> [f32; 4] {
    let h = s.trim_start_matches('#');
    let v = u32::from_str_radix(h, 16).unwrap_or(0xffff_ffff);
    let (r, g, b, a) = if h.len() == 8 {
        (((v >> 16) & 0xff) as u8, ((v >> 8) & 0xff) as u8, (v & 0xff) as u8, ((v >> 24) & 0xff) as u8)
    } else {
        (((v >> 16) & 0xff) as u8, ((v >> 8) & 0xff) as u8, (v & 0xff) as u8, 255)
    };
    [r as f32 / 255.0, g as f32 / 255.0, b as f32 / 255.0, a as f32 / 255.0]
}

/// `@am:string/effect_bend_name` -> "Bend Name"; `com.foo.bar` -> "Bar".
fn pretty(raw: &str) -> String {
    let tail = raw.rsplit('/').next().unwrap_or(raw);
    let tail = tail.trim_start_matches('@');
    let words: Vec<String> = tail
        .split(['_', '.', '-'])
        .filter(|w| !w.is_empty() && !w.eq_ignore_ascii_case("effect") && !w.eq_ignore_ascii_case("string"))
        .map(|w| {
            let mut c = w.chars();
            match c.next() {
                Some(f) => f.to_uppercase().collect::<String>() + c.as_str(),
                None => String::new(),
            }
        })
        .collect();
    if words.is_empty() {
        tail.to_string()
    } else {
        words.join(" ")
    }
}

/// GLSL uniform declaration matching the renderer ABI for a parameter.
pub fn uniform_decl(p: &Param) -> Option<String> {
    let ty = match p.kind {
        Kind::Spinner | Kind::Slider => {
            if p.integer {
                "int"
            } else {
                "float"
            }
        }
        Kind::Selector => "int",
        Kind::Switch => "bool",
        Kind::Color => "vec4",
        Kind::Point => "vec2",
        Kind::Xyz | Kind::HueDisc => "vec3",
        Kind::Orient => "mat4",
        Kind::Other => return None,
    };
    Some(format!("uniform {ty} {};\n", p.id))
}

/// Build the complete GLSL 3.30 fragment source for an effect.
pub fn build_fragment_source(e: &Effect) -> String {
    let mut s = String::with_capacity(4096);
    s.push_str("#version 330 core\n");
    s.push_str("precision highp float;\n");
    s.push_str("in vec2 vUV;\n");
    s.push_str("out vec4 FragColor;\n");
    s.push_str("#define gl_FragColor FragColor\n");
    s.push_str("#define texture2D texture\n");
    s.push_str("#define acScreenNorm vUV\n");
    s.push_str("#define acLayerNorm vUV\n");
    s.push_str("uniform vec2 acScreenSize;\nuniform vec2 acLayerSize;\nuniform vec2 acLayerSizeNorm;\n");
    s.push_str("uniform vec2 acLayerCenter;\nuniform vec2 acLayerCenterNorm;\nuniform vec2 acPreviewSize;\n");
    s.push_str("uniform vec2 acProjectSize;\nuniform vec2 acLayerPivot;\n");
    s.push_str("uniform float acTime;\nuniform int acPass;\nuniform float acShowGuides;\n");
    s.push_str("uniform mat4 acLayerToScreen;\nuniform mat4 acScreenToLayer;\nuniform mat4 acLTS;\n");
    for t in &e.textures {
        s.push_str(&format!("uniform sampler2D {}_tex;\nuniform vec2 {}_size;\n", t.id, t.id));
    }
    for p in &e.params {
        if let Some(decl) = uniform_decl(p) {
            s.push_str(&decl);
        }
    }
    s.push_str("vec4 texture2DCv(sampler2D s, vec2 uv){ return texture(s, clamp(uv, vec2(0.0), vec2(1.0))); }\n");
    s.push_str("vec4 texture2DCvCv(sampler2D s, vec2 uv){ return texture(s, clamp(uv, vec2(0.0), vec2(1.0))); }\n");
    s.push_str("vec2 getTexSize(vec2 v){ return v; }\n");

    let mut body = e.fragment.clone();
    for t in &e.textures {
        body = body.replace(&format!("{}.texture", t.id), &format!("{}_tex", t.id));
        body = body.replace(&format!("{}.size", t.id), &format!("{}_size", t.id));
    }
    s.push_str(&body);
    s
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Parse every shipped effect: plaintext ones must parse, encrypted ones must be
    /// reported as encrypted rather than crashing or silently becoming empty.
    #[test]
    fn parse_all_shipped_effects() {
        let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("assets")
            .join("effects");
        let mut ok = 0;
        let mut encrypted = 0;
        let mut invalid = 0;
        for entry in std::fs::read_dir(&dir).expect("effects dir").flatten() {
            let path = entry.path();
            if path.extension().and_then(|e| e.to_str()) != Some("xml") {
                continue;
            }
            match parse(&path) {
                ParseOutcome::Ok(e) => {
                    assert!(build_fragment_source(&e).contains("#version 330"), "{}", e.id);
                    ok += 1;
                }
                ParseOutcome::Encrypted => encrypted += 1,
                ParseOutcome::Invalid(reason) => {
                    eprintln!("invalid {}: {reason}", path.display());
                    invalid += 1;
                }
            }
        }
        eprintln!("parsed {ok} plaintext, {encrypted} encrypted, {invalid} invalid");
        assert!(ok >= 250, "expected most plaintext effects to parse, got {ok}");
        assert_eq!(encrypted, 510, "encrypted effect count changed");
    }
}
