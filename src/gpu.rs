//! GPU side: compiles effect fragment shaders and runs the pass chain with glow/OpenGL.

use crate::effect::{build_fragment_source, Effect, Kind, Value};
use crate::preset::{Fill, SceneFrame, ShapeKind};
use glow::HasContext;
use std::collections::HashMap;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::Arc;

pub struct Snapshot {
    pub chain: Vec<(Arc<Effect>, Vec<Value>)>,
    pub time: f32,
    pub image: Option<Arc<image::RgbaImage>>,
    pub image_id: u64,
    pub canvas: (u32, u32),
    pub export: Option<PathBuf>,
}

/// Everything needed to draw one preset frame.
pub struct SceneSnapshot {
    pub frame: SceneFrame,
    pub effects: Arc<HashMap<String, Arc<Effect>>>,
    pub media: Arc<HashMap<String, Arc<image::RgbaImage>>>,
    pub export_png: Option<PathBuf>,
    /// Render every frame and pipe it to ffmpeg.
    pub export_mp4: Option<VideoJob>,
}

pub struct VideoJob {
    pub scene: Arc<crate::preset::Scene>,
    pub effects: Arc<HashMap<String, Arc<Effect>>>,
    pub path: PathBuf,
    pub fps: f32,
    pub frames: usize,
}

struct Target {
    tex: glow::Texture,
    fb: glow::Framebuffer,
    w: u32,
    h: u32,
}

struct Binding {
    unit: u32,
    id: String,
    tex: glow::Texture,
    size: (u32, u32),
}

pub struct Gpu {
    quad_vao: glow::VertexArray,
    quad_vbo: glow::Buffer,
    blit_prog: glow::Program,
    fill_prog: glow::Program,
    comp_prog: glow::Program,
    programs: HashMap<String, Option<glow::Program>>,
    src: Option<glow::Texture>,
    src_id: u64,
    src_size: (u32, u32),
    ping: [Option<Target>; 2],
    aux: HashMap<String, Option<Target>>,
    res: HashMap<String, Option<(glow::Texture, u32, u32)>>,
    assets: PathBuf,
    // Scene rendering targets, sized to the preset's export resolution.
    scene: Option<Target>,
    layer: [Option<Target>; 2],
    media_tex: HashMap<String, Option<(glow::Texture, u32, u32)>>,
}

const QUAD_VERT: &str = r#"#version 330 core
layout(location = 0) in vec2 aPos;
out vec2 vUV;
void main() {
    vUV = aPos * 0.5 + 0.5;
    gl_Position = vec4(aPos, 0.0, 1.0);
}
"#;

const BLIT_FRAG: &str = r#"#version 330 core
in vec2 vUV;
out vec4 FragColor;
uniform sampler2D tex;
void main() { FragColor = texture(tex, vUV); }
"#;

/// Draws one layer's fill (solid, gradient or image) inside a rect, in scene pixels.
const FILL_FRAG: &str = r#"#version 330 core
in vec2 vUV;
out vec4 FragColor;
uniform vec2 u_size;
uniform vec4 u_rect;   // cx, cy, half_w, half_h (scene pixels, y down)
uniform int u_kind;    // 0 color, 1 gradient, 2 image
uniform vec4 u_col_a;
uniform vec4 u_col_b;
uniform vec2 u_g0;
uniform vec2 u_g1;
uniform int u_shape;   // 0 rect, 1 circle, 2 roundrect, 3 plus, else rect
uniform sampler2D u_tex;
void main() {
    vec2 p = vec2(vUV.x * u_size.x, (1.0 - vUV.y) * u_size.y);
    vec2 lo = u_rect.xy - u_rect.zw;
    vec2 hi = u_rect.xy + u_rect.zw;
    if (p.x < lo.x || p.y < lo.y || p.x > hi.x || p.y > hi.y) {
        FragColor = vec4(0.0);
        return;
    }
    vec2 uv = (p - lo) / max(u_rect.zw * 2.0, vec2(1.0));
    vec4 col;
    if (u_kind == 0) {
        col = u_col_a;
    } else if (u_kind == 1) {
        vec2 d = u_g1 - u_g0;
        float t = clamp(dot(uv - u_g0, d) / max(dot(d, d), 1e-6), 0.0, 1.0);
        col = mix(u_col_a, u_col_b, t);
    } else {
        col = texture(u_tex, vec2(uv.x, 1.0 - uv.y));
    }
    vec2 c = uv * 2.0 - 1.0;
    float mask = 1.0;
    if (u_shape == 1) {
        mask = 1.0 - smoothstep(0.97, 1.0, length(c));
    } else if (u_shape == 2) {
        vec2 q = abs(c) - 0.8;
        float d = length(max(q, 0.0)) + min(max(q.x, q.y), 0.0) - 0.2;
        mask = 1.0 - smoothstep(-0.01, 0.01, d);
    } else if (u_shape == 3) {
        mask = 1.0 - smoothstep(0.28, 0.32, min(abs(c.x), abs(c.y)));
    }
    col.a *= mask;
    FragColor = col;
}
"#;

/// Composites the finished layer over the scene with straight alpha.
const COMP_FRAG: &str = r#"#version 330 core
in vec2 vUV;
out vec4 FragColor;
uniform sampler2D u_layer;
uniform float u_opacity;
void main() {
    vec4 c = texture(u_layer, vUV);
    FragColor = vec4(c.rgb, c.a * u_opacity);
}
"#;

impl Gpu {
    pub fn new(gl: &glow::Context) -> Self {
        unsafe {
            let quad_vao = gl.create_vertex_array().expect("vao");
            let quad_vbo = gl.create_buffer().expect("vbo");
            gl.bind_vertex_array(Some(quad_vao));
            gl.bind_buffer(glow::ARRAY_BUFFER, Some(quad_vbo));
            let verts: [f32; 6] = [-1.0, -1.0, 3.0, -1.0, -1.0, 3.0];
            gl.buffer_data_u8_slice(glow::ARRAY_BUFFER, as_bytes(&verts), glow::STATIC_DRAW);
            gl.enable_vertex_attrib_array(0);
            gl.vertex_attrib_pointer_f32(0, 2, glow::FLOAT, false, 0, 0);
            gl.bind_vertex_array(None);

            let blit_prog = link_checked(gl, QUAD_VERT, BLIT_FRAG)
                .map_err(|e| eprintln!("blit shader: {e}"))
                .unwrap_or_else(|_| unsafe { gl.create_program().expect("program") });
            let fill_prog = link_checked(gl, QUAD_VERT, FILL_FRAG)
                .map_err(|e| eprintln!("fill shader: {e}"))
                .unwrap_or_else(|_| unsafe { gl.create_program().expect("program") });
            let comp_prog = link_checked(gl, QUAD_VERT, COMP_FRAG)
                .map_err(|e| eprintln!("composite shader: {e}"))
                .unwrap_or_else(|_| unsafe { gl.create_program().expect("program") });

            Self {
                quad_vao,
                quad_vbo,
                blit_prog,
                fill_prog,
                comp_prog,
                programs: HashMap::new(),
                src: None,
                src_id: u64::MAX,
                src_size: (1, 1),
                ping: [None, None],
                aux: HashMap::new(),
                res: HashMap::new(),
                assets: PathBuf::new(),
                scene: None,
                layer: [None, None],
                media_tex: HashMap::new(),
            }
        }
    }

    pub fn set_assets_root(&mut self, p: PathBuf) {
        self.assets = p;
    }

    /// Compile one effect's shader and report the error, if any.
    pub fn compile(&mut self, gl: &glow::Context, effect: &Effect) -> Result<(), String> {
        if let Some(existing) = self.programs.get(&effect.id) {
            return match existing {
                Some(_) => Ok(()),
                None => Err("shader failed to compile earlier".into()),
            };
        }
        let src = build_fragment_source(effect);
        match link_checked(gl, QUAD_VERT, &src) {
            Ok(p) => {
                self.programs.insert(effect.id.clone(), Some(p));
                Ok(())
            }
            Err(e) => {
                self.programs.insert(effect.id.clone(), None);
                Err(e)
            }
        }
    }

    pub fn paint(&mut self, gl: &glow::Context, s: &Snapshot, vp: Viewport) {
        let (cw, ch) = (s.canvas.0.max(1), s.canvas.1.max(1));
        unsafe {
            self.ensure_source(gl, s);
            ensure_target(gl, &mut self.ping[0], cw, ch);
            ensure_target(gl, &mut self.ping[1], cw, ch);

            let mut cur_tex = self.src.expect("source texture");
            let mut cur_size = self.src_size;

            for (ei, (effect, values)) in s.chain.iter().enumerate() {
                if !self.programs.contains_key(&effect.id) {
                    if let Err(e) = self.compile(gl, effect) {
                        eprintln!("effect '{}' failed to compile: {e}", effect.name);
                    }
                }
                let Some(prog) = self.programs.get(&effect.id).and_then(|p| *p) else {
                    continue;
                };
                let pass_count = effect.passes.len().max(1);

                for pi in 0..pass_count {
                    let last = pi + 1 == pass_count;
                    let target_name = effect.passes.get(pi).and_then(|p| p.target.clone());

                    // Choose the destination framebuffer, alternating ping-pong
                    // targets per pass so a shader never samples the texture it writes.
                    let (dst_fb, dst_tex, dst_size) = if !last && target_name.is_some() {
                        let name = target_name.clone().unwrap();
                        let ds = effect
                            .textures
                            .iter()
                            .find(|t| t.id == name)
                            .map(|t| t.downsample.max(1))
                            .unwrap_or(1) as u32;
                        let key = format!("{ei}:{name}");
                        let slot = self.aux.entry(key).or_insert(None);
                        ensure_target(gl, slot, (cw / ds).max(1), (ch / ds).max(1));
                        let t = slot.as_ref().unwrap();
                        (t.fb, t.tex, (t.w, t.h))
                    } else {
                        let idx = (ei + pi) % 2;
                        ensure_target(gl, &mut self.ping[idx], cw, ch);
                        let t = self.ping[idx].as_ref().unwrap();
                        (t.fb, t.tex, (t.w, t.h))
                    };

                    // Collect texture bindings before touching GL state.
                    let mut bindings = Vec::with_capacity(effect.textures.len());
                    for (unit, t) in effect.textures.iter().enumerate() {
                        let (tex, size) = match t.src_type.as_str() {
                            "comp" => (self.src.unwrap_or(cur_tex), self.src_size),
                            "buffer" => match self.aux.get(&format!("{ei}:{}", t.id)).and_then(|o| o.as_ref()) {
                                Some(a) => (a.tex, (a.w, a.h)),
                                None => (cur_tex, cur_size),
                            },
                            "image" => match &t.src {
                                Some(src) => self.resource_texture(gl, src),
                                None => (cur_tex, cur_size),
                            },
                            // content and anything unrecognised sample the effect input
                            _ => (cur_tex, cur_size),
                        };
                        bindings.push(Binding {
                            unit: unit as u32,
                            id: t.id.clone(),
                            tex,
                            size,
                        });
                    }

                    gl.bind_framebuffer(glow::FRAMEBUFFER, Some(dst_fb));
                    gl.viewport(0, 0, dst_size.0 as i32, dst_size.1 as i32);
                    gl.disable(glow::SCISSOR_TEST);
                    gl.use_program(Some(prog));
                    set_common_uniforms(gl, prog, dst_size, s.time, pi as i32);

                    for b in &bindings {
                        bind_sampler(gl, prog, b.unit, &b.id, b.tex, b.size);
                    }
                    for (pi, p) in effect.params.iter().enumerate() {
                        set_param(gl, prog, &p.id, &p.kind, values[pi]);
                    }

                    gl.bind_vertex_array(Some(self.quad_vao));
                    gl.draw_arrays(glow::TRIANGLES, 0, 3);

                    cur_tex = dst_tex;
                    cur_size = dst_size;
                }
            }

            // Final blit into the egui viewport rect.
            gl.bind_framebuffer(glow::FRAMEBUFFER, None);
            gl.viewport(vp.x, vp.y, vp.w, vp.h);
            gl.scissor(vp.x, vp.y, vp.w, vp.h);
            gl.enable(glow::SCISSOR_TEST);
            gl.use_program(Some(self.blit_prog));
            gl.active_texture(glow::TEXTURE0);
            gl.bind_texture(glow::TEXTURE_2D, Some(cur_tex));
            if let Some(l) = gl.get_uniform_location(self.blit_prog, "tex") {
                gl.uniform_1_i32(Some(&l), 0);
            }
            gl.bind_vertex_array(Some(self.quad_vao));
            gl.draw_arrays(glow::TRIANGLES, 0, 3);

            if let Some(path) = &s.export {
                self.export_frame(gl, cur_tex, cw, ch, path);
            }

            // Leave a clean state for egui.
            gl.bind_framebuffer(glow::FRAMEBUFFER, None);
            gl.bind_vertex_array(None);
            gl.use_program(None);
            gl.bind_texture(glow::TEXTURE_2D, None);
            gl.disable(glow::SCISSOR_TEST);
        }
    }

    fn ensure_source(&mut self, gl: &glow::Context, s: &Snapshot) {
        unsafe {
            if self.src_id == s.image_id && self.src.is_some() {
                return;
            }
            let (w, h) = s.image.as_ref().map(|i| i.dimensions()).unwrap_or((256, 256));
            let fallback;
            let data: &[u8] = match &s.image {
                Some(img) => img.as_raw(),
                None => {
                    fallback = checker();
                    &fallback
                }
            };
            let tex = self.src.unwrap_or_else(|| gl.create_texture().expect("tex"));
            gl.bind_texture(glow::TEXTURE_2D, Some(tex));
            gl.tex_parameter_i32(glow::TEXTURE_2D, glow::TEXTURE_MIN_FILTER, glow::LINEAR as i32);
            gl.tex_parameter_i32(glow::TEXTURE_2D, glow::TEXTURE_MAG_FILTER, glow::LINEAR as i32);
            gl.tex_parameter_i32(glow::TEXTURE_2D, glow::TEXTURE_WRAP_S, glow::CLAMP_TO_EDGE as i32);
            gl.tex_parameter_i32(glow::TEXTURE_2D, glow::TEXTURE_WRAP_T, glow::CLAMP_TO_EDGE as i32);
            gl.pixel_store_i32(glow::UNPACK_ALIGNMENT, 1);
            gl.tex_image_2d(
                glow::TEXTURE_2D,
                0,
                glow::RGBA8 as i32,
                w as i32,
                h as i32,
                0,
                glow::RGBA,
                glow::UNSIGNED_BYTE,
                glow::PixelUnpackData::Slice(Some(data)),
            );
            self.src = Some(tex);
            self.src_id = s.image_id;
            self.src_size = (w, h);
        }
    }

    fn resource_texture(&mut self, gl: &glow::Context, src: &str) -> (glow::Texture, (u32, u32)) {
        if let Some(Some(v)) = self.res.get(src) {
            return (v.0, (v.1, v.2));
        }
        let path = self.assets.join(src);
        let value = match load_texture(gl, &path) {
            Ok((tex, w, h)) => Some((tex, w, h)),
            Err(e) => {
                eprintln!("resource {src}: {e}");
                None
            }
        };
        self.res.insert(src.to_string(), value);
        match value {
            Some((tex, w, h)) => (tex, (w, h)),
            None => (self.src.unwrap(), self.src_size),
        }
    }

    fn export_frame(&self, gl: &glow::Context, tex: glow::Texture, w: u32, h: u32, path: &Path) {
        unsafe {
            let fb = gl.create_framebuffer().expect("fb");
            gl.bind_framebuffer(glow::FRAMEBUFFER, Some(fb));
            gl.framebuffer_texture_2d(glow::FRAMEBUFFER, glow::COLOR_ATTACHMENT0, glow::TEXTURE_2D, Some(tex), 0);
            let mut buf = vec![0u8; (w * h * 4) as usize];
            gl.pixel_store_i32(glow::PACK_ALIGNMENT, 1);
            gl.read_pixels(
                0,
                0,
                w as i32,
                h as i32,
                glow::RGBA,
                glow::UNSIGNED_BYTE,
                glow::PixelPackData::Slice(Some(&mut buf)),
            );
            gl.bind_framebuffer(glow::FRAMEBUFFER, None);
            gl.delete_framebuffer(fb);

            if let Some(mut img) = image::RgbaImage::from_raw(w, h, buf) {
                image::imageops::flip_vertical_in_place(&mut img);
                if let Err(e) = img.save(path) {
                    eprintln!("export: {e}");
                }
            }
        }
    }

    /// Draw a preset frame in the egui viewport, plus any requested exports.
    pub fn paint_scene(&mut self, gl: &glow::Context, s: &SceneSnapshot, vp: Viewport) {
        let (w, h) = (s.frame.width.max(1), s.frame.height.max(1));
        unsafe {
            self.render_scene(gl, &s.frame, &s.effects, &s.media);

            let scene_tex = self.scene.as_ref().expect("scene target").tex;
            gl.bind_framebuffer(glow::FRAMEBUFFER, None);
            gl.viewport(vp.x, vp.y, vp.w, vp.h);
            gl.scissor(vp.x, vp.y, vp.w, vp.h);
            gl.enable(glow::SCISSOR_TEST);
            gl.use_program(Some(self.blit_prog));
            gl.active_texture(glow::TEXTURE0);
            gl.bind_texture(glow::TEXTURE_2D, Some(scene_tex));
            if let Some(l) = gl.get_uniform_location(self.blit_prog, "tex") {
                gl.uniform_1_i32(Some(&l), 0);
            }
            gl.bind_vertex_array(Some(self.quad_vao));
            gl.draw_arrays(glow::TRIANGLES, 0, 3);
            gl.disable(glow::SCISSOR_TEST);

            if let Some(path) = &s.export_png {
                self.export_frame(gl, scene_tex, w, h, path);
            }
            if let Some(job) = &s.export_mp4 {
                self.export_video(gl, job, &s.media);
            }

            gl.bind_framebuffer(glow::FRAMEBUFFER, None);
            gl.bind_vertex_array(None);
            gl.use_program(None);
            gl.bind_texture(glow::TEXTURE_2D, None);
        }
    }

    fn render_scene(
        &mut self,
        gl: &glow::Context,
        frame: &SceneFrame,
        effects: &HashMap<String, Arc<Effect>>,
        media: &HashMap<String, Arc<image::RgbaImage>>,
    ) {
        let (w, h) = (frame.width.max(1), frame.height.max(1));
        unsafe {
            ensure_target(gl, &mut self.scene, w, h);
            let scene_fb = self.scene.as_ref().unwrap().fb;
            gl.bind_framebuffer(glow::FRAMEBUFFER, Some(scene_fb));
            gl.viewport(0, 0, w as i32, h as i32);
            gl.disable(glow::SCISSOR_TEST);
            gl.disable(glow::BLEND);
            gl.clear_color(frame.bg[0], frame.bg[1], frame.bg[2], frame.bg[3]);
            gl.clear(glow::COLOR_BUFFER_BIT);

            for (li, layer) in frame.layers.iter().enumerate() {
                if matches!(layer.fill, Fill::None) && layer.effects.is_empty() {
                    continue;
                }

                ensure_target(gl, &mut self.layer[0], w, h);
                {
                    let t = self.layer[0].as_ref().unwrap();
                    gl.bind_framebuffer(glow::FRAMEBUFFER, Some(t.fb));
                }
                gl.viewport(0, 0, w as i32, h as i32);
                gl.disable(glow::BLEND);
                gl.clear_color(0.0, 0.0, 0.0, 0.0);
                gl.clear(glow::COLOR_BUFFER_BIT);

                self.draw_fill(gl, layer, w, h, media);

                let mut cur_tex = self.layer[0].as_ref().unwrap().tex;
                let mut cur_size = (w, h);
                for (ei, (id, values)) in layer.effects.iter().enumerate() {
                    let Some(def) = effects.get(id) else { continue };
                    if let Err(e) = self.compile(gl, def) {
                        eprintln!("effect '{}' failed to compile: {e}", def.name);
                        continue;
                    }
                    let Some(prog) = self.programs.get(id).and_then(|p| *p) else { continue };
                    let (tex, size) = self.apply_effect(
                        gl,
                        def,
                        prog,
                        values,
                        cur_tex,
                        cur_size,
                        frame.time,
                        li * 64 + ei,
                        (w, h),
                        media,
                    );
                    cur_tex = tex;
                    cur_size = size;
                }

                gl.bind_framebuffer(glow::FRAMEBUFFER, Some(scene_fb));
                gl.viewport(0, 0, w as i32, h as i32);
                gl.enable(glow::BLEND);
                gl.blend_func(glow::SRC_ALPHA, glow::ONE_MINUS_SRC_ALPHA);
                gl.use_program(Some(self.comp_prog));
                gl.active_texture(glow::TEXTURE0);
                gl.bind_texture(glow::TEXTURE_2D, Some(cur_tex));
                if let Some(l) = gl.get_uniform_location(self.comp_prog, "u_layer") {
                    gl.uniform_1_i32(Some(&l), 0);
                }
                if let Some(l) = gl.get_uniform_location(self.comp_prog, "u_opacity") {
                    gl.uniform_1_f32(Some(&l), layer.opacity);
                }
                gl.bind_vertex_array(Some(self.quad_vao));
                gl.draw_arrays(glow::TRIANGLES, 0, 3);
                gl.disable(glow::BLEND);
                let _ = cur_size;
            }
        }
    }

    fn draw_fill(
        &mut self,
        gl: &glow::Context,
        layer: &crate::preset::LayerDraw,
        w: u32,
        h: u32,
        media: &HashMap<String, Arc<image::RgbaImage>>,
    ) {
        unsafe {
            let prog = self.fill_prog;
            gl.use_program(Some(prog));
            let mut kind = 0i32;
            let mut ca = [0.0f32; 4];
            let mut cb = [0.0f32; 4];
            let mut g0 = [0.0f32; 2];
            let mut g1 = [1.0f32; 2];
            let mut tex = self.layer[0].as_ref().expect("layer target").tex;
            match &layer.fill {
                Fill::Color(c) => ca = *c,
                Fill::Gradient(a, b, s, e) => {
                    kind = 1;
                    ca = *a;
                    cb = *b;
                    g0 = *s;
                    g1 = *e;
                }
                Fill::Media(uri) => match self.media_texture(gl, uri, media) {
                    Some((t, _, _)) => {
                        kind = 2;
                        tex = t;
                    }
                    None => ca = [0.45, 0.45, 0.5, 0.8],
                },
                Fill::None => {}
            }
            set_vec4(gl, prog, "u_rect", layer.rect);
            set_vec2(gl, prog, "u_size", w as f32, h as f32);
            set_vec4(gl, prog, "u_col_a", ca);
            set_vec4(gl, prog, "u_col_b", cb);
            set_vec2(gl, prog, "u_g0", g0[0], g0[1]);
            set_vec2(gl, prog, "u_g1", g1[0], g1[1]);
            if let Some(l) = gl.get_uniform_location(prog, "u_kind") {
                gl.uniform_1_i32(Some(&l), kind);
            }
            let shape = match layer.shape {
                ShapeKind::Circle => 1,
                ShapeKind::RoundRect => 2,
                ShapeKind::Plus => 3,
                _ => 0,
            };
            if let Some(l) = gl.get_uniform_location(prog, "u_shape") {
                gl.uniform_1_i32(Some(&l), shape);
            }
            gl.active_texture(glow::TEXTURE0);
            gl.bind_texture(glow::TEXTURE_2D, Some(tex));
            if let Some(l) = gl.get_uniform_location(prog, "u_tex") {
                gl.uniform_1_i32(Some(&l), 0);
            }
            gl.bind_vertex_array(Some(self.quad_vao));
            gl.draw_arrays(glow::TRIANGLES, 0, 3);
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn apply_effect(
        &mut self,
        gl: &glow::Context,
        effect: &Effect,
        prog: glow::Program,
        values: &[Value],
        input_tex: glow::Texture,
        input_size: (u32, u32),
        time: f32,
        seed: usize,
        size: (u32, u32),
        media: &HashMap<String, Arc<image::RgbaImage>>,
    ) -> (glow::Texture, (u32, u32)) {
        unsafe {
            let pass_count = effect.passes.len().max(1);
            let mut cur_tex = input_tex;
            let mut cur_size = input_size;

            for pi in 0..pass_count {
                let last = pi + 1 == pass_count;
                let target_name = effect.passes.get(pi).and_then(|p| p.target.clone());

                let (dst_fb, dst_tex, dst_size) = if !last && target_name.is_some() {
                    let name = target_name.clone().unwrap();
                    let ds = effect
                        .textures
                        .iter()
                        .find(|t| t.id == name)
                        .map(|t| t.downsample.max(1))
                        .unwrap_or(1) as u32;
                    let key = format!("{seed}:{name}");
                    let slot = self.aux.entry(key).or_insert(None);
                    ensure_target(gl, slot, (size.0 / ds).max(1), (size.1 / ds).max(1));
                    let t = slot.as_ref().unwrap();
                    (t.fb, t.tex, (t.w, t.h))
                } else {
                    // Never write into the texture we are sampling: pick whichever
                    // ping-pong slot is not the current input.
                    let other = if self.layer[0].as_ref().map(|t| t.tex) == Some(cur_tex) {
                        1
                    } else {
                        0
                    };
                    ensure_target(gl, &mut self.layer[other], size.0, size.1);
                    let t = self.layer[other].as_ref().unwrap();
                    (t.fb, t.tex, (t.w, t.h))
                };

                let mut bindings: Vec<Binding> = Vec::with_capacity(effect.textures.len());
                for (unit, t) in effect.textures.iter().enumerate() {
                    let (tex, s) = match t.src_type.as_str() {
                        "buffer" => match self
                            .aux
                            .get(&format!("{seed}:{}", t.id))
                            .and_then(|o| o.as_ref())
                        {
                            Some(a) => (a.tex, (a.w, a.h)),
                            None => (cur_tex, cur_size),
                        },
                        "image" => match &t.src {
                            Some(src) => self.resource_texture(gl, src),
                            None => (cur_tex, cur_size),
                        },
                        // content, comp, and anything else sample the effect input
                        _ => (cur_tex, cur_size),
                    };
                    bindings.push(Binding {
                        unit: unit as u32,
                        id: t.id.clone(),
                        tex,
                        size: s,
                    });
                }
                let _ = media;

                gl.bind_framebuffer(glow::FRAMEBUFFER, Some(dst_fb));
                gl.viewport(0, 0, dst_size.0 as i32, dst_size.1 as i32);
                gl.disable(glow::SCISSOR_TEST);
                gl.disable(glow::BLEND);
                gl.use_program(Some(prog));
                set_common_uniforms(gl, prog, dst_size, time, pi as i32);
                for b in &bindings {
                    bind_sampler(gl, prog, b.unit, &b.id, b.tex, b.size);
                }
                for (pi2, p) in effect.params.iter().enumerate() {
                    let v = values.get(pi2).copied().unwrap_or(p.value);
                    set_param(gl, prog, &p.id, &p.kind, v);
                }
                gl.bind_vertex_array(Some(self.quad_vao));
                gl.draw_arrays(glow::TRIANGLES, 0, 3);

                cur_tex = dst_tex;
                cur_size = dst_size;
            }
            (cur_tex, cur_size)
        }
    }

    fn media_texture(
        &mut self,
        gl: &glow::Context,
        uri: &str,
        media: &HashMap<String, Arc<image::RgbaImage>>,
    ) -> Option<(glow::Texture, u32, u32)> {
        if let Some(v) = self.media_tex.get(uri) {
            return *v;
        }
        let value = media.get(uri).and_then(|img| upload_image(gl, img).ok());
        self.media_tex.insert(uri.to_string(), value);
        value
    }

    fn read_scene(&self, gl: &glow::Context, w: u32, h: u32) -> Vec<u8> {
        unsafe {
            let fb = self.scene.as_ref().expect("scene target").fb;
            gl.bind_framebuffer(glow::FRAMEBUFFER, Some(fb));
            let mut buf = vec![0u8; (w * h * 4) as usize];
            gl.pixel_store_i32(glow::PACK_ALIGNMENT, 1);
            gl.read_pixels(
                0,
                0,
                w as i32,
                h as i32,
                glow::RGBA,
                glow::UNSIGNED_BYTE,
                glow::PixelPackData::Slice(Some(&mut buf)),
            );
            gl.bind_framebuffer(glow::FRAMEBUFFER, None);
            buf
        }
    }

    fn export_video(
        &mut self,
        gl: &glow::Context,
        job: &VideoJob,
        media: &HashMap<String, Arc<image::RgbaImage>>,
    ) {
        let w = job.scene.export_width.max(1);
        let h = job.scene.export_height.max(1);
        let size = format!("{w}x{h}");
        let fps = format!("{}", job.fps.max(1.0));
        let mut child = match Command::new("ffmpeg")
            .args([
                "-y", "-f", "rawvideo", "-pix_fmt", "rgba", "-s", &size, "-r", &fps, "-i", "-",
                "-vf", "vflip", "-an", "-c:v", "libx264", "-pix_fmt", "yuv420p", "-crf", "18",
            ])
            .arg(&job.path)
            .stdin(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
        {
            Ok(c) => c,
            Err(e) => {
                eprintln!("ffmpeg tidak tersedia: {e}");
                return;
            }
        };
        if let Some(mut stdin) = child.stdin.take() {
            let total_ms = job.scene.total_ms;
            for i in 0..job.frames {
                let t_ms = (i as f32 * 1000.0 / job.fps).min(total_ms);
                let frame = job.scene.frame_at(t_ms, &job.effects);
                self.render_scene(gl, &frame, &job.effects, media);
                let buf = self.read_scene(gl, w, h);
                if stdin.write_all(&buf).is_err() {
                    break;
                }
            }
        }
        let _ = child.wait();
    }
}

fn ensure_target(gl: &glow::Context, slot: &mut Option<Target>, w: u32, h: u32) {
    unsafe {
        if let Some(t) = slot {
            if t.w == w && t.h == h {
                return;
            }
        }
        if let Some(t) = slot.take() {
            gl.delete_texture(t.tex);
            gl.delete_framebuffer(t.fb);
        }
        let tex = gl.create_texture().expect("target tex");
        gl.bind_texture(glow::TEXTURE_2D, Some(tex));
        gl.tex_parameter_i32(glow::TEXTURE_2D, glow::TEXTURE_MIN_FILTER, glow::LINEAR as i32);
        gl.tex_parameter_i32(glow::TEXTURE_2D, glow::TEXTURE_MAG_FILTER, glow::LINEAR as i32);
        gl.tex_parameter_i32(glow::TEXTURE_2D, glow::TEXTURE_WRAP_S, glow::CLAMP_TO_EDGE as i32);
        gl.tex_parameter_i32(glow::TEXTURE_2D, glow::TEXTURE_WRAP_T, glow::CLAMP_TO_EDGE as i32);
        gl.tex_image_2d(
            glow::TEXTURE_2D,
            0,
            glow::RGBA8 as i32,
            w as i32,
            h as i32,
            0,
            glow::RGBA,
            glow::UNSIGNED_BYTE,
            glow::PixelUnpackData::Slice(None),
        );
        let fb = gl.create_framebuffer().expect("target fb");
        gl.bind_framebuffer(glow::FRAMEBUFFER, Some(fb));
        gl.framebuffer_texture_2d(glow::FRAMEBUFFER, glow::COLOR_ATTACHMENT0, glow::TEXTURE_2D, Some(tex), 0);
        gl.bind_framebuffer(glow::FRAMEBUFFER, None);
        *slot = Some(Target { tex, fb, w, h });
    }
}

fn set_common_uniforms(gl: &glow::Context, prog: glow::Program, size: (u32, u32), time: f32, pass: i32) {
    unsafe {
        let (w, h) = (size.0 as f32, size.1 as f32);
        let ident: [f32; 16] = [
            1.0, 0.0, 0.0, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 0.0, 1.0,
        ];
        u2f(gl, prog, "acScreenSize", w, h);
        u2f(gl, prog, "acLayerSize", w, h);
        u2f(gl, prog, "acLayerSizeNorm", 1.0, 1.0);
        u2f(gl, prog, "acLayerCenter", 0.5, 0.5);
        u2f(gl, prog, "acLayerCenterNorm", 0.5, 0.5);
        u2f(gl, prog, "acPreviewSize", w, h);
        u2f(gl, prog, "acProjectSize", w, h);
        u2f(gl, prog, "acLayerPivot", 0.0, 0.0);
        u1f(gl, prog, "acTime", time);
        u1f(gl, prog, "acShowGuides", 0.0);
        if let Some(l) = gl.get_uniform_location(prog, "acPass") {
            gl.uniform_1_i32(Some(&l), pass);
        }
        for name in ["acLayerToScreen", "acScreenToLayer", "acLTS"] {
            if let Some(l) = gl.get_uniform_location(prog, name) {
                gl.uniform_matrix_4_f32_slice(Some(&l), false, &ident);
            }
        }
    }
}

fn bind_sampler(gl: &glow::Context, prog: glow::Program, unit: u32, id: &str, tex: glow::Texture, size: (u32, u32)) {
    unsafe {
        gl.active_texture(glow::TEXTURE0 + unit);
        gl.bind_texture(glow::TEXTURE_2D, Some(tex));
        if let Some(l) = gl.get_uniform_location(prog, &format!("{id}_tex")) {
            gl.uniform_1_i32(Some(&l), unit as i32);
        }
        u2f(gl, prog, &format!("{id}_size"), size.0 as f32, size.1 as f32);
    }
}

fn set_param(gl: &glow::Context, prog: glow::Program, id: &str, _kind: &Kind, value: Value) {
    unsafe {
        let Some(l) = gl.get_uniform_location(prog, id) else {
            return;
        };
        match value {
            Value::F(v) => gl.uniform_1_f32(Some(&l), v),
            Value::I(v) => gl.uniform_1_i32(Some(&l), v),
            Value::B(v) => gl.uniform_1_i32(Some(&l), v as i32),
            Value::V2(v) => gl.uniform_2_f32(Some(&l), v[0], v[1]),
            Value::V3(v) => gl.uniform_3_f32(Some(&l), v[0], v[1], v[2]),
            Value::V4(v) => gl.uniform_4_f32(Some(&l), v[0], v[1], v[2], v[3]),
        }
    }
}

fn u1f(gl: &glow::Context, prog: glow::Program, name: &str, x: f32) {
    unsafe {
        if let Some(l) = gl.get_uniform_location(prog, name) {
            gl.uniform_1_f32(Some(&l), x);
        }
    }
}

fn u2f(gl: &glow::Context, prog: glow::Program, name: &str, x: f32, y: f32) {
    unsafe {
        if let Some(l) = gl.get_uniform_location(prog, name) {
            gl.uniform_2_f32(Some(&l), x, y);
        }
    }
}

fn set_vec2(gl: &glow::Context, prog: glow::Program, name: &str, x: f32, y: f32) {
    u2f(gl, prog, name, x, y);
}

fn set_vec4(gl: &glow::Context, prog: glow::Program, name: &str, v: [f32; 4]) {
    unsafe {
        if let Some(l) = gl.get_uniform_location(prog, name) {
            gl.uniform_4_f32(Some(&l), v[0], v[1], v[2], v[3]);
        }
    }
}

#[derive(Clone, Copy)]
pub struct Viewport {
    pub x: i32,
    pub y: i32,
    pub w: i32,
    pub h: i32,
}

fn link_checked(gl: &glow::Context, vert: &str, frag: &str) -> Result<glow::Program, String> {
    unsafe {
        let vs = compile_stage(gl, glow::VERTEX_SHADER, vert)?;
        let fs = compile_stage(gl, glow::FRAGMENT_SHADER, frag)?;
        let prog = gl.create_program()?;
        gl.attach_shader(prog, vs);
        gl.attach_shader(prog, fs);
        gl.link_program(prog);
        gl.detach_shader(prog, vs);
        gl.detach_shader(prog, fs);
        gl.delete_shader(vs);
        gl.delete_shader(fs);
        if !gl.get_program_link_status(prog) {
            let log = gl.get_program_info_log(prog);
            gl.delete_program(prog);
            return Err(log);
        }
        Ok(prog)
    }
}

fn compile_stage(gl: &glow::Context, stage: u32, src: &str) -> Result<glow::Shader, String> {
    unsafe {
        let sh = gl.create_shader(stage)?;
        gl.shader_source(sh, src);
        gl.compile_shader(sh);
        if !gl.get_shader_compile_status(sh) {
            let log = gl.get_shader_info_log(sh);
            gl.delete_shader(sh);
            return Err(log);
        }
        Ok(sh)
    }
}

fn load_texture(gl: &glow::Context, path: &Path) -> Result<(glow::Texture, u32, u32), String> {
    let img = image::open(path).map_err(|e| e.to_string())?.to_rgba8();
    let (w, h) = img.dimensions();
    unsafe {
        let tex = gl.create_texture()?;
        gl.bind_texture(glow::TEXTURE_2D, Some(tex));
        gl.tex_parameter_i32(glow::TEXTURE_2D, glow::TEXTURE_MIN_FILTER, glow::LINEAR as i32);
        gl.tex_parameter_i32(glow::TEXTURE_2D, glow::TEXTURE_MAG_FILTER, glow::LINEAR as i32);
        gl.tex_parameter_i32(glow::TEXTURE_2D, glow::TEXTURE_WRAP_S, glow::CLAMP_TO_EDGE as i32);
        gl.tex_parameter_i32(glow::TEXTURE_2D, glow::TEXTURE_WRAP_T, glow::CLAMP_TO_EDGE as i32);
        gl.pixel_store_i32(glow::UNPACK_ALIGNMENT, 1);
        gl.tex_image_2d(
            glow::TEXTURE_2D,
            0,
            glow::RGBA8 as i32,
            w as i32,
            h as i32,
            0,
            glow::RGBA,
            glow::UNSIGNED_BYTE,
            glow::PixelUnpackData::Slice(Some(img.as_raw())),
        );
        Ok((tex, w, h))
    }
}

fn as_bytes(v: &[f32]) -> &[u8] {
    // SAFETY: read-only byte view of an f32 slice for the VBO upload.
    unsafe { std::slice::from_raw_parts(v.as_ptr() as *const u8, std::mem::size_of_val(v)) }
}

fn upload_image(gl: &glow::Context, img: &image::RgbaImage) -> Result<(glow::Texture, u32, u32), String> {
    let (w, h) = img.dimensions();
    unsafe {
        let tex = gl.create_texture()?;
        gl.bind_texture(glow::TEXTURE_2D, Some(tex));
        gl.tex_parameter_i32(glow::TEXTURE_2D, glow::TEXTURE_MIN_FILTER, glow::LINEAR as i32);
        gl.tex_parameter_i32(glow::TEXTURE_2D, glow::TEXTURE_MAG_FILTER, glow::LINEAR as i32);
        gl.tex_parameter_i32(glow::TEXTURE_2D, glow::TEXTURE_WRAP_S, glow::CLAMP_TO_EDGE as i32);
        gl.tex_parameter_i32(glow::TEXTURE_2D, glow::TEXTURE_WRAP_T, glow::CLAMP_TO_EDGE as i32);
        gl.pixel_store_i32(glow::UNPACK_ALIGNMENT, 1);
        gl.tex_image_2d(
            glow::TEXTURE_2D,
            0,
            glow::RGBA8 as i32,
            w as i32,
            h as i32,
            0,
            glow::RGBA,
            glow::UNSIGNED_BYTE,
            glow::PixelUnpackData::Slice(Some(img.as_raw())),
        );
        Ok((tex, w, h))
    }
}

/// Built-in test image so the preview works before a file is opened.
fn checker() -> Vec<u8> {
    let (w, h) = (256u32, 256u32);
    let mut out = Vec::with_capacity((w * h * 4) as usize);
    for y in 0..h {
        for x in 0..w {
            let c = if ((x / 32) + (y / 32)) % 2 == 0 { 210 } else { 90 };
            out.extend_from_slice(&[c, (c as f32 * 0.6) as u8, 255 - c, 255]);
        }
    }
    out
}
