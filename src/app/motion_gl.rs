//! Draws a moving cover: the still cover with the effects of `skratch::motion` over it, into a
//! texture egui shows. Nothing is simulated. A particle's place follows from its number and the
//! time, so any moment can be drawn, and the blurs of bloom and glow are made once and kept.
//! Every target holds the picture with its top in row 0, which is how egui reads a texture.
use eframe::{egui, egui_glow::ShaderVersion, glow};
use glow::HasContext as _;
use skratch::motion::{Effect, Kind, MASK_SIDE, Mask, Motion};
use std::sync::Arc;

/// Seconds after which the particles' paths come round again. Time is wrapped to this before it
/// reaches the GPU, so it keeps its precision after hours.
const PERIOD: f64 = 1024.0;
/// Side of the blurs kept for bloom and glow. They are soft, so this is plenty.
const LIGHT: i32 = 256;
/// Side of the noise tile the fog is made of; also in `motion_fog.frag`.
const NOISE: i32 = 256;

/// One output texture each; playback has one, the editor another.
pub struct Renderer {
    core: Core,
    id: egui::TextureId,
}

impl Renderer {
    pub fn new(frame: &mut eframe::Frame) -> Result<Self, String> {
        let gl = frame.gl().ok_or("there is no OpenGL context")?.clone();
        let core = Core::new(gl)?;
        let id = frame.register_native_glow_texture(core.out);
        Ok(Self { core, id })
    }

    /// `cover`: Arc::ptr_eq tells whether it changed. `side`: output pixels. `time`: seconds.
    /// `beat`: 0..1.
    pub fn render(
        &mut self,
        _frame: &mut eframe::Frame,
        cover: &Arc<egui::ColorImage>,
        motion: &Motion,
        side: u32,
        time: f64,
        beat: f32,
    ) -> egui::TextureId {
        self.core.render(cover, motion, side, time, beat);
        self.id
    }

    pub fn id(&self) -> egui::TextureId {
        self.id
    }

    pub fn destroy(&mut self) {
        self.core.destroy();
    }
}

/// Draws frames to be written to a file instead of shown.
pub struct Offscreen {
    core: Core,
}

impl Offscreen {
    pub fn new(frame: &eframe::Frame) -> Result<Self, String> {
        let gl = frame.gl().ok_or("there is no OpenGL context")?.clone();
        Ok(Self {
            core: Core::new(gl)?,
        })
    }

    /// Like `Renderer::render`, with the picture in `out`: rows from the top, four bytes a pixel.
    pub fn render(
        &mut self,
        cover: &Arc<egui::ColorImage>,
        motion: &Motion,
        side: u32,
        time: f64,
        beat: f32,
        out: &mut Vec<u8>,
    ) {
        self.core.render(cover, motion, side, time, beat);
        self.core.read(out);
    }
}

impl Drop for Offscreen {
    fn drop(&mut self) {
        self.core.destroy();
        // egui never knew this one
        unsafe { self.core.gl.delete_texture(self.core.out) };
    }
}

/// What a kept blur was made from, besides the cover (which clears them all).
#[derive(Clone, Copy, PartialEq)]
struct LightKey {
    mask: usize,
    /// Below 0 for glow.
    threshold: f32,
    /// Blur width, a share of the side.
    sigma: f32,
    /// The colour that should bloom, if one was picked.
    color: Option<[u8; 3]>,
}

struct Programs {
    copy: glow::Program,
    bright: glow::Program,
    blur: glow::Program,
    light: glow::Program,
    fog: glow::Program,
    sway: glow::Program,
    particle: glow::Program,
}

#[derive(Clone, Copy)]
enum Blend {
    Replace,
    Over,
    Screen,
    Add,
}

struct Core {
    gl: Arc<glow::Context>,
    programs: Programs,
    vao: glow::VertexArray,
    fbo: glow::Framebuffer,
    /// Owned by egui once registered.
    out: glow::Texture,
    side: i32,
    max_side: i32,
    /// The other half of the back and forth that Sway needs, and its side.
    scratch: Option<(glow::Texture, i32)>,
    white: glow::Texture,
    noise: glow::Texture,
    work: [glow::Texture; 2],
    cover: Option<(Arc<egui::ColorImage>, glow::Texture)>,
    /// Holding the `Arc` keeps its address from being given to another mask.
    masks: Vec<(Arc<Vec<u8>>, glow::Texture)>,
    lights: Vec<(LightKey, glow::Texture)>,
    destroyed: bool,
}

impl Core {
    fn new(gl: Arc<glow::Context>) -> Result<Self, String> {
        let header = match ShaderVersion::get(&gl) {
            ShaderVersion::Gl140 => "#version 140\n",
            ShaderVersion::Es300 => {
                "#version 300 es\nprecision highp float;\nprecision highp int;\nprecision highp sampler2D;\n"
            }
            _ => return Err("moving covers need OpenGL 3.1 or OpenGL ES 3.0".into()),
        };
        unsafe {
            let saved = Saved::take(&gl);
            let core = Self::build(gl.clone(), header);
            saved.restore(&gl);
            core
        }
    }

    unsafe fn build(gl: Arc<glow::Context>, header: &str) -> Result<Self, String> {
        macro_rules! shader {
            ($name:literal) => {
                include_str!(concat!("shaders/motion_", $name))
            };
        }
        unsafe {
            let full = shader!("full.vert");
            let programs = Programs {
                copy: program(&gl, header, full, shader!("copy.frag"))?,
                bright: program(&gl, header, full, shader!("bright.frag"))?,
                blur: program(&gl, header, full, shader!("blur.frag"))?,
                light: program(&gl, header, full, shader!("light.frag"))?,
                fog: program(&gl, header, full, shader!("fog.frag"))?,
                sway: program(&gl, header, full, shader!("sway.frag"))?,
                particle: program(
                    &gl,
                    header,
                    shader!("particle.vert"),
                    shader!("particle.frag"),
                )?,
            };
            let vao = gl.create_vertex_array()?;
            let fbo = gl.create_framebuffer()?;
            gl.active_texture(glow::TEXTURE0);
            let out = texture(&gl, glow::LINEAR, glow::CLAMP_TO_EDGE)?;
            storage(&gl, glow::RGBA8, 1, 1, Some(&[0, 0, 0, 255]));
            let white = texture(&gl, glow::LINEAR, glow::CLAMP_TO_EDGE)?;
            storage(&gl, glow::R8, 1, 1, Some(&[255]));
            let noise = texture(&gl, glow::LINEAR, glow::REPEAT)?;
            storage(&gl, glow::R8, NOISE, NOISE, Some(&noise_tile()));
            let mut work = [out; 2];
            for slot in &mut work {
                *slot = texture(&gl, glow::LINEAR_MIPMAP_LINEAR, glow::CLAMP_TO_EDGE)?;
                storage(&gl, glow::RGB10_A2, LIGHT, LIGHT, None);
            }
            gl.bind_framebuffer(glow::FRAMEBUFFER, Some(fbo));
            for target in [out, work[0]] {
                gl.framebuffer_texture_2d(
                    glow::FRAMEBUFFER,
                    glow::COLOR_ATTACHMENT0,
                    glow::TEXTURE_2D,
                    Some(target),
                    0,
                );
                let status = gl.check_framebuffer_status(glow::FRAMEBUFFER);
                if status != glow::FRAMEBUFFER_COMPLETE {
                    return Err(format!("the framebuffer is incomplete ({status:#x})"));
                }
            }
            let max_side = gl.get_parameter_i32(glow::MAX_TEXTURE_SIZE);
            Ok(Self {
                gl,
                programs,
                vao,
                fbo,
                out,
                side: 1,
                max_side,
                scratch: None,
                white,
                noise,
                work,
                cover: None,
                masks: Vec::new(),
                lights: Vec::new(),
                destroyed: false,
            })
        }
    }

    fn render(
        &mut self,
        cover: &Arc<egui::ColorImage>,
        motion: &Motion,
        side: u32,
        time: f64,
        beat: f32,
    ) {
        if self.destroyed {
            return;
        }
        let gl = self.gl.clone();
        unsafe {
            let saved = Saved::take(&gl);
            self.draw(cover, motion, side, time, beat);
            saved.restore(&gl);
        }
    }

    /// The picture last drawn.
    fn read(&self, out: &mut Vec<u8>) {
        let gl = &self.gl;
        out.resize((self.side * self.side * 4) as usize, 0);
        unsafe {
            let saved = Saved::take(gl);
            self.target(self.out, self.side);
            gl.read_pixels(
                0,
                0,
                self.side,
                self.side,
                glow::RGBA,
                glow::UNSIGNED_BYTE,
                glow::PixelPackData::Slice(Some(out)),
            );
            saved.restore(gl);
        }
    }

    unsafe fn draw(
        &mut self,
        cover: &Arc<egui::ColorImage>,
        motion: &Motion,
        side: u32,
        time: f64,
        beat: f32,
    ) {
        let gl = self.gl.clone();
        let side = (side.min(self.max_side as u32) as i32).max(1);
        let time = if time.is_finite() { time } else { 0.0 };
        unsafe {
            gl.disable(glow::SCISSOR_TEST);
            gl.disable(glow::DEPTH_TEST);
            gl.disable(glow::CULL_FACE);
            gl.bind_vertex_array(Some(self.vao));
            gl.active_texture(glow::TEXTURE0);
            if side != self.side {
                gl.bind_texture(glow::TEXTURE_2D, Some(self.out));
                storage(&gl, glow::RGBA8, side, side, None);
                self.side = side;
            }
            self.upload_cover(cover);

            // the effects that are drawn, each with its mask's texture
            let mut drawn: Vec<(&Effect, glow::Texture, Option<&Mask>)> = Vec::new();
            let mut kept = Vec::new();
            for effect in motion.effects.iter().filter(|e| e.on) {
                let Some(id) = effect.mask else {
                    drawn.push((effect, self.white, None));
                    continue;
                };
                let Some(mask) = motion.masks.iter().find(|m| m.id == id) else {
                    continue;
                };
                if let Some(texture) = self.mask_texture(&mask.shaped) {
                    kept.push(texture);
                    drawn.push((effect, texture, Some(mask)));
                }
            }
            self.masks.retain(|(_, texture)| {
                let keep = kept.contains(texture);
                if !keep {
                    gl.delete_texture(*texture);
                }
                keep
            });

            let cover_texture = self.cover.as_ref().map_or(self.white, |c| c.1);
            let mut used = Vec::new();
            let lights: Vec<Option<glow::Texture>> = drawn
                .iter()
                .map(|&(effect, texture, mask)| {
                    let key = light_key(&effect.kind, mask)?;
                    let light = match self.lights.iter().find(|(k, _)| *k == key) {
                        Some((_, light)) => *light,
                        None => {
                            let shaped = mask.map(|m| m.shaped.as_slice());
                            let most = match key.color {
                                Some([r, g, b]) => level(egui::Color32::from_rgb(r, g, b)),
                                None => brightest(cover, shaped),
                            };
                            let light = self.build_light(key, cover_texture, texture, most)?;
                            self.lights.push((key, light));
                            light
                        }
                    };
                    used.push(light);
                    Some(light)
                })
                .collect();
            self.lights.retain(|(_, texture)| {
                let keep = used.contains(texture);
                if !keep {
                    gl.delete_texture(*texture);
                }
                keep
            });

            // Sway and light read the picture so far from one texture and write the other, so
            // start on the one that makes the last pass end in the output
            let reads = |kind: &Kind, light: &Option<glow::Texture>| {
                light.is_some() || matches!(kind, Kind::Sway(_))
            };
            let swaps = drawn
                .iter()
                .zip(&lights)
                .filter(|((e, ..), light)| reads(&e.kind, light))
                .count();
            let mut pair = [self.out, self.out];
            if swaps > 0 {
                pair[1] = self.scratch_texture(side);
            }
            let mut at = swaps % 2;

            self.target(pair[at], side);
            self.pass(self.programs.copy, side, Blend::Replace);
            self.bind(0, cover_texture);
            gl.draw_arrays(glow::TRIANGLES, 0, 3);

            let u = (time / PERIOD).rem_euclid(1.0) as f32;
            for (&(effect, mask, _), light) in drawn.iter().zip(&lights) {
                let under = pair[at];
                if reads(&effect.kind, light) {
                    at = 1 - at;
                    self.target(pair[at], side);
                }
                let (react, beat) = (limit(effect.beat, 0.0, 1.0), limit(beat, 0.0, 1.0));
                // light also sinks between beats, or a bright one would hardly seem to move
                let swell = if light.is_some() {
                    react * (1.8 * beat - 0.7)
                } else {
                    react * beat
                };
                self.effect(&effect.kind, mask, *light, under, side, time, u, swell);
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    unsafe fn effect(
        &self,
        kind: &Kind,
        mask: glow::Texture,
        light: Option<glow::Texture>,
        under: glow::Texture,
        side: i32,
        time: f64,
        u: f32,
        swell: f32,
    ) {
        let gl = &self.gl;
        // where something that happens `rate` times a second is, 0 to 1
        let turn = |rate: f32| (time * f64::from(rate)).rem_euclid(1.0) as f32;
        let rgb = |c: [u8; 3]| c.map(|v| f32::from(v) / 255.0);
        unsafe {
            match kind {
                Kind::Bloom(b) => {
                    let Some(light) = light else { return };
                    let p = self.programs.light;
                    self.pass(p, side, Blend::Replace);
                    let wave = if b.period > 0.05 {
                        (turn(1.0 / b.period) * std::f32::consts::TAU).sin()
                    } else {
                        0.0
                    };
                    let strength = limit(b.intensity, 0.0, 4.0)
                        * (1.0 + 0.8 * limit(b.pulse, 0.0, 1.0) * wave)
                        * (1.0 + swell)
                        * 2.2;
                    self.set(p, "u_color", &rgb(b.color));
                    self.set(p, "u_strength", &[strength]);
                    self.set(p, "u_edge", &[-1.0, -1.0]);
                    self.bind(0, light);
                    self.bind(2, under);
                    gl.draw_arrays(glow::TRIANGLES, 0, 3);
                }
                Kind::Glow(g) => {
                    let Some(light) = light else { return };
                    let p = self.programs.light;
                    self.pass(p, side, Blend::Replace);
                    let phase = turn(limit(g.speed, 0.0, 20.0)) * std::f32::consts::TAU;
                    let strength = limit(g.intensity, 0.0, 4.0)
                        * (0.82 + 0.18 * phase.cos())
                        * (1.0 + swell)
                        * 0.65;
                    let soft = limit(g.softness, 0.0, 1.0);
                    self.set(p, "u_color", &rgb(g.color));
                    self.set(p, "u_strength", &[strength]);
                    self.set(p, "u_edge", &[0.14 * (1.0 - soft), 0.2 + 0.75 * soft]);
                    self.bind(0, light);
                    self.bind(1, mask);
                    self.bind(2, under);
                    gl.draw_arrays(glow::TRIANGLES, 0, 3);
                }
                Kind::Particles(s) => {
                    let (sin, cos) = limit(s.direction, -36000.0, 36000.0).to_radians().sin_cos();
                    self.particles(
                        mask,
                        side,
                        u,
                        Cloud {
                            kind: 0,
                            count: count(s.density, 500.0),
                            size: limit(s.size, 0.0, 0.2) * 0.5 * (1.0 + 0.35 * swell),
                            speed: limit(s.speed, 0.0, 3.0),
                            dir: [cos, sin],
                            p: [
                                limit(s.variation, 0.0, 1.0),
                                limit(s.turbulence, 0.0, 1.0),
                                limit(s.lifetime, 0.2, 120.0),
                                0.0,
                            ],
                            color: rgb(s.color),
                            opacity: limit(s.opacity, 0.0, 1.0) * (1.0 + 0.6 * swell),
                            blend: Blend::Over,
                        },
                    );
                }
                Kind::Rain(r) => self.particles(
                    mask,
                    side,
                    u,
                    Cloud {
                        kind: 1,
                        count: count(r.density, 900.0),
                        size: 0.0,
                        speed: limit(r.speed, 0.0, 6.0),
                        dir: [limit(r.angle, -70.0, 70.0).to_radians().tan(), 0.0],
                        p: [
                            limit(r.streak, 0.0, 0.4),
                            limit(r.depth, 0.0, 1.0),
                            0.0,
                            0.0,
                        ],
                        color: rgb(r.color),
                        opacity: limit(r.opacity, 0.0, 1.0) * (1.0 + 0.8 * swell),
                        blend: Blend::Over,
                    },
                ),
                Kind::Snow(s) => self.particles(
                    mask,
                    side,
                    u,
                    Cloud {
                        kind: 2,
                        count: count(s.density, 700.0),
                        size: limit(s.size, 0.0, 0.04) * 0.5 * (1.0 + 0.3 * swell),
                        speed: limit(s.speed, 0.0, 3.0),
                        dir: [limit(s.wind, -2.0, 2.0), 0.0],
                        p: [limit(s.drift, 0.0, 1.0), 0.0, 0.0, 0.0],
                        color: rgb(s.color),
                        opacity: limit(s.opacity, 0.0, 1.0) * (1.0 + 0.3 * swell),
                        blend: Blend::Over,
                    },
                ),
                Kind::Embers(e) => self.particles(
                    mask,
                    side,
                    u,
                    Cloud {
                        kind: 3,
                        count: count(e.density, 360.0),
                        size: limit(e.size, 0.0, 0.1) * 0.5 * (1.0 + 0.3 * swell),
                        speed: limit(e.speed, 0.0, 3.0),
                        dir: [0.0, 0.0],
                        p: [
                            limit(e.turbulence, 0.0, 1.0),
                            limit(e.lifetime, 0.2, 120.0),
                            limit(e.flicker, 0.0, 1.0),
                            limit(e.brightness, 0.0, 2.0) * (1.0 + 0.8 * swell),
                        ],
                        color: rgb(e.color),
                        opacity: 1.0,
                        blend: Blend::Screen,
                    },
                ),
                Kind::Dust(d) => self.particles(
                    mask,
                    side,
                    u,
                    Cloud {
                        kind: 4,
                        count: count(d.density, 550.0),
                        size: limit(d.size, 0.0, 0.02) * 0.5 * (1.0 + 0.3 * swell),
                        speed: limit(d.speed, 0.0, 1.0),
                        dir: [0.0, 0.0],
                        p: [0.0; 4],
                        color: rgb(d.color),
                        opacity: limit(d.opacity, 0.0, 1.0) * (1.0 + 0.9 * swell),
                        blend: Blend::Screen,
                    },
                ),
                Kind::Fog(f) => {
                    let p = self.programs.fog;
                    self.pass(p, side, Blend::Over);
                    let freq = 2.2 / limit(f.scale, 0.05, 4.0);
                    let density = limit(f.density, 0.0, 1.0);
                    let turbulence = limit(f.turbulence, 0.0, 1.0);
                    let speed = f64::from(limit(f.speed, 0.0, 2.0));
                    let (sin, cos) = f64::from(limit(f.direction, -36000.0, 36000.0))
                        .to_radians()
                        .sin_cos();
                    let drift = [cos * speed, sin * speed];
                    let churn = (0.008 + speed * 0.5) * f64::from(turbulence);
                    // cover sides a second to tiles of noise
                    let tiles = [
                        f64::from(freq) / f64::from(NOISE),
                        1.7 * f64::from(freq) / f64::from(NOISE),
                    ];
                    let octaves = |velocity: [f64; 2], out: &mut [f32]| {
                        let (mut x, mut y) =
                            (velocity[0] * tiles[0] * time, velocity[1] * tiles[1] * time);
                        for (i, o) in out.chunks_mut(2).enumerate() {
                            // finer clouds move a little faster, so the shapes keep changing
                            let quick = 1.0 + 0.11 * i as f64;
                            o[0] = (x * quick).rem_euclid(1.0) as f32;
                            o[1] = (y * quick).rem_euclid(1.0) as f32;
                            // the same turn and doubling as the shader's next octave
                            (x, y) = (2.0 * (0.8 * x - 0.6 * y), 2.0 * (0.6 * x + 0.8 * y));
                        }
                    };
                    let mut off = [0.0f32; 22];
                    octaves(drift, &mut off[..10]);
                    octaves([drift[0] + churn * 0.7, drift[1] - churn], &mut off[10..16]);
                    octaves([drift[0] - churn, drift[1] - churn * 0.5], &mut off[16..]);
                    let at = gl.get_uniform_location(p, "u_off");
                    gl.uniform_2_f32_slice(at.as_ref(), &off);
                    let edge = 0.72 - 0.38 * density;
                    self.set(p, "u_freq", &[freq]);
                    self.set(p, "u_turb", &[turbulence]);
                    self.set(p, "u_cover", &[edge - 0.26, edge + 0.3]);
                    let [r, g, b] = rgb(f.color);
                    let opacity = limit(f.opacity, 0.0, 1.0) * (1.0 + 0.6 * swell);
                    self.set(p, "u_color", &[r, g, b, opacity.min(1.0)]);
                    self.bind(1, mask);
                    self.bind(2, self.noise);
                    gl.draw_arrays(glow::TRIANGLES, 0, 3);
                }
                Kind::Sway(s) => {
                    self.bind(0, under);
                    let p = self.programs.sway;
                    self.pass(p, side, Blend::Replace);
                    let (sin, cos) = limit(s.direction, -36000.0, 36000.0).to_radians().sin_cos();
                    let speed = limit(s.speed, 0.0, 10.0);
                    self.set(p, "u_dir", &[cos, sin]);
                    self.set(p, "u_amount", &[limit(s.amount, 0.0, 0.1) * (1.0 + swell)]);
                    self.set(p, "u_length", &[limit(s.scale, 0.02, 4.0)]);
                    self.set(
                        p,
                        "u_phase",
                        &[turn(speed), turn(speed * 0.618), turn(speed * 1.29)],
                    );
                    self.bind(1, mask);
                    gl.draw_arrays(glow::TRIANGLES, 0, 3);
                }
            }
        }
    }

    unsafe fn particles(&self, mask: glow::Texture, side: i32, u: f32, cloud: Cloud) {
        let gl = &self.gl;
        if cloud.count == 0 {
            return;
        }
        unsafe {
            let p = self.programs.particle;
            self.pass(p, side, cloud.blend);
            let kind = gl.get_uniform_location(p, "u_kind");
            gl.uniform_1_i32(kind.as_ref(), cloud.kind);
            self.set(p, "u_u", &[u]);
            self.set(p, "u_period", &[PERIOD as f32]);
            self.set(p, "u_size", &[cloud.size]);
            self.set(p, "u_speed", &[cloud.speed]);
            self.set(p, "u_dir", &cloud.dir);
            self.set(p, "u_p", &cloud.p);
            let [r, g, b] = cloud.color;
            self.set(p, "u_color", &[r, g, b, cloud.opacity.min(1.0)]);
            self.bind(1, mask);
            gl.draw_arrays_instanced(glow::TRIANGLE_STRIP, 0, 4, cloud.count);
        }
    }

    /// The blur of what gives off light, made once for one cover, mask and setting.
    unsafe fn build_light(
        &self,
        key: LightKey,
        cover: glow::Texture,
        mask: glow::Texture,
        most: f32,
    ) -> Option<glow::Texture> {
        let gl = &self.gl;
        let p = &self.programs;
        unsafe {
            gl.active_texture(glow::TEXTURE0);
            let result = texture(gl, glow::LINEAR, glow::CLAMP_TO_EDGE).ok()?;
            storage(gl, glow::RGB10_A2, LIGHT, LIGHT, None);

            self.target(self.work[0], LIGHT);
            self.pass(p.bright, LIGHT, Blend::Replace);
            self.set(p.bright, "u_threshold", &[key.threshold]);
            self.set(p.bright, "u_level", &[most]);
            self.bind(0, cover);
            self.bind(1, mask);
            gl.draw_arrays(glow::TRIANGLES, 0, 3);
            self.bind(0, self.work[0]);
            gl.generate_mipmap(glow::TEXTURE_2D);

            let sigma = key.sigma * LIGHT as f32;
            // bloom is a tight halo and a wide one together
            let blurs: &[(f32, f32)] = if key.threshold < 0.0 {
                &[(1.0, 1.0)]
            } else {
                &[(0.3, 0.55), (1.0, 0.45)]
            };
            for (i, &(width, weight)) in blurs.iter().enumerate() {
                let sigma = (sigma * width).max(0.6);
                self.target(self.work[1], LIGHT);
                self.pass(p.blur, LIGHT, Blend::Replace);
                self.set(p.blur, "u_sigma", &[sigma]);
                self.set(p.blur, "u_axis", &[1.0, 0.0]);
                self.set(p.blur, "u_weight", &[1.0]);
                self.bind(0, self.work[0]);
                gl.draw_arrays(glow::TRIANGLES, 0, 3);
                self.bind(0, self.work[1]);
                gl.generate_mipmap(glow::TEXTURE_2D);

                self.target(result, LIGHT);
                let blend = if i == 0 { Blend::Replace } else { Blend::Add };
                self.pass(p.blur, LIGHT, blend);
                self.set(p.blur, "u_axis", &[0.0, 1.0]);
                self.set(p.blur, "u_weight", &[weight]);
                gl.draw_arrays(glow::TRIANGLES, 0, 3);
            }
            Some(result)
        }
    }

    unsafe fn upload_cover(&mut self, cover: &Arc<egui::ColorImage>) {
        if let Some((have, _)) = &self.cover
            && Arc::ptr_eq(have, cover)
        {
            return;
        }
        let gl = self.gl.clone();
        unsafe {
            for (_, light) in self.lights.drain(..) {
                gl.delete_texture(light);
            }
            if let Some((_, old)) = self.cover.take() {
                gl.delete_texture(old);
            }
            let [w, h] = cover.size;
            if w == 0 || h == 0 || w.max(h) > self.max_side as usize {
                return;
            }
            let Ok(t) = texture(&gl, glow::LINEAR_MIPMAP_LINEAR, glow::CLAMP_TO_EDGE) else {
                return;
            };
            let bytes: Vec<u8> = cover.pixels.iter().flat_map(|c| c.to_array()).collect();
            storage(&gl, glow::RGBA8, w as i32, h as i32, Some(&bytes));
            gl.generate_mipmap(glow::TEXTURE_2D);
            self.cover = Some((cover.clone(), t));
        }
    }

    /// The texture of a shaped mask, made when it is new. None for one that is not filled in.
    unsafe fn mask_texture(&mut self, shaped: &Arc<Vec<u8>>) -> Option<glow::Texture> {
        if let Some((_, t)) = self.masks.iter().find(|(m, _)| Arc::ptr_eq(m, shaped)) {
            return Some(*t);
        }
        if shaped.len() != MASK_SIDE * MASK_SIDE {
            return None;
        }
        unsafe {
            let t = texture(&self.gl, glow::LINEAR, glow::CLAMP_TO_EDGE).ok()?;
            let side = MASK_SIDE as i32;
            storage(&self.gl, glow::R8, side, side, Some(shaped));
            self.masks.push((shaped.clone(), t));
            Some(t)
        }
    }

    unsafe fn scratch_texture(&mut self, side: i32) -> glow::Texture {
        unsafe {
            self.gl.active_texture(glow::TEXTURE0);
            if let Some((t, have)) = self.scratch {
                if have != side {
                    self.gl.bind_texture(glow::TEXTURE_2D, Some(t));
                    storage(&self.gl, glow::RGBA8, side, side, None);
                    self.scratch = Some((t, side));
                }
                return t;
            }
            // without one, Sway reads what it writes: wrong, but harmless
            let Ok(t) = texture(&self.gl, glow::LINEAR, glow::CLAMP_TO_EDGE) else {
                return self.out;
            };
            storage(&self.gl, glow::RGBA8, side, side, None);
            self.scratch = Some((t, side));
            t
        }
    }

    unsafe fn target(&self, texture: glow::Texture, side: i32) {
        unsafe {
            self.gl.bind_framebuffer(glow::FRAMEBUFFER, Some(self.fbo));
            self.gl.framebuffer_texture_2d(
                glow::FRAMEBUFFER,
                glow::COLOR_ATTACHMENT0,
                glow::TEXTURE_2D,
                Some(texture),
                0,
            );
            self.gl.viewport(0, 0, side, side);
        }
    }

    /// The program, how it lands on the target, and the target's side.
    unsafe fn pass(&self, program: glow::Program, side: i32, blend: Blend) {
        let gl = &self.gl;
        unsafe {
            gl.use_program(Some(program));
            self.set(program, "u_side", &[side as f32]);
            let (source, rest) = match blend {
                Blend::Replace => {
                    gl.disable(glow::BLEND);
                    return;
                }
                Blend::Over => (glow::ONE, glow::ONE_MINUS_SRC_ALPHA),
                Blend::Screen => (glow::ONE, glow::ONE_MINUS_SRC_COLOR),
                Blend::Add => (glow::ONE, glow::ONE),
            };
            gl.enable(glow::BLEND);
            gl.blend_equation(glow::FUNC_ADD);
            // the target's alpha is left as it is: the picture stays opaque
            gl.blend_func_separate(source, rest, glow::ZERO, glow::ONE);
        }
    }

    unsafe fn set(&self, program: glow::Program, name: &str, v: &[f32]) {
        let gl = &self.gl;
        unsafe {
            // a uniform a shader does not use has no location, and setting None does nothing
            let at = gl.get_uniform_location(program, name);
            match *v {
                [x] => gl.uniform_1_f32(at.as_ref(), x),
                [x, y] => gl.uniform_2_f32(at.as_ref(), x, y),
                [x, y, z] => gl.uniform_3_f32(at.as_ref(), x, y, z),
                [x, y, z, w] => gl.uniform_4_f32(at.as_ref(), x, y, z, w),
                _ => unreachable!(),
            }
        }
    }

    unsafe fn bind(&self, unit: u32, texture: glow::Texture) {
        unsafe {
            self.gl.active_texture(glow::TEXTURE0 + unit);
            self.gl.bind_texture(glow::TEXTURE_2D, Some(texture));
            self.gl.active_texture(glow::TEXTURE0);
        }
    }

    fn destroy(&mut self) {
        if std::mem::replace(&mut self.destroyed, true) {
            return;
        }
        let gl = &self.gl;
        unsafe {
            let p = &self.programs;
            for program in [p.copy, p.bright, p.blur, p.light, p.fog, p.sway, p.particle] {
                gl.delete_program(program);
            }
            gl.delete_vertex_array(self.vao);
            gl.delete_framebuffer(self.fbo);
            let textures = [self.white, self.noise, self.work[0], self.work[1]]
                .into_iter()
                .chain(self.scratch.take().map(|s| s.0))
                .chain(self.cover.take().map(|c| c.1))
                .chain(self.masks.drain(..).map(|m| m.1))
                .chain(self.lights.drain(..).map(|l| l.1));
            for t in textures {
                gl.delete_texture(t);
            }
            // egui owns the output and frees it with its painter; until then it holds nothing
            let bound = gl.get_parameter_texture(glow::TEXTURE_BINDING_2D);
            gl.bind_texture(glow::TEXTURE_2D, Some(self.out));
            storage(gl, glow::RGBA8, 1, 1, Some(&[0, 0, 0, 255]));
            gl.bind_texture(glow::TEXTURE_2D, bound);
        }
    }
}

/// One family of particles, ready to draw. What `p` and `dir` mean is in the vertex shader.
struct Cloud {
    kind: i32,
    count: i32,
    size: f32,
    speed: f32,
    dir: [f32; 2],
    p: [f32; 4],
    color: [f32; 3],
    opacity: f32,
    blend: Blend,
}

/// A setting from a file, kept in range. Anything that is not a number becomes `lo`.
fn limit(v: f32, lo: f32, hi: f32) -> f32 {
    if v.is_nan() { lo } else { v.clamp(lo, hi) }
}

fn count(density: f32, most: f32) -> i32 {
    (limit(density, 0.0, 1.0) * most).round() as i32
}

/// How bright a colour is for bloom, 0 to 1. The same as in motion_bright.frag.
fn level(c: egui::Color32) -> f32 {
    let [r, g, b] = [c.r(), c.g(), c.b()].map(|v| f32::from(v) / 255.0);
    0.6 * r.max(g).max(b) + 0.4 * (0.2126 * r + 0.7152 * g + 0.0722 * b)
}

/// How bright the brightest part of a cover inside a mask is, leaving out a few stray pixels.
fn brightest(cover: &egui::ColorImage, mask: Option<&[u8]>) -> f32 {
    const STEP: usize = 4;
    let [w, h] = cover.size;
    let mut found = [0usize; 256];
    for y in (0..MASK_SIDE).step_by(STEP) {
        for x in (0..MASK_SIDE).step_by(STEP) {
            if mask.is_none_or(|m| m[y * MASK_SIDE + x] > 127)
                && let Some(c) = (cover.pixels).get(y * h / MASK_SIDE * w + x * w / MASK_SIDE)
            {
                found[(level(*c) * 255.0) as usize] += 1;
            }
        }
    }
    let stray = found.iter().sum::<usize>() / 200;
    let mut above = 0;
    let at = (0..256).rev().find(|&i| {
        above += found[i];
        above > stray
    });
    at.map_or(1.0, |i| i as f32 / 255.0)
}

fn light_key(kind: &Kind, mask: Option<&Mask>) -> Option<LightKey> {
    let (threshold, sigma) = match kind {
        Kind::Bloom(b) => (limit(b.threshold, 0.0, 1.0), limit(b.radius, 0.0, 0.5)),
        Kind::Glow(g) => (
            -1.0,
            limit(g.spread, 0.0, 0.5)
                .max(limit(g.softness, 0.0, 1.0) * 0.05)
                .max(0.004),
        ),
        _ => return None,
    };
    Some(LightKey {
        mask: mask.map_or(0, |m| Arc::as_ptr(&m.shaped) as usize),
        threshold,
        sigma,
        color: mask.and_then(|m| m.color).filter(|_| threshold >= 0.0),
    })
}

/// The same random tile every time.
fn noise_tile() -> Vec<u8> {
    let mut state = 0x2545_f491_u32;
    (0..NOISE * NOISE)
        .map(|_| {
            state ^= state << 13;
            state ^= state >> 17;
            state ^= state << 5;
            (state >> 24) as u8
        })
        .collect()
}

unsafe fn program(
    gl: &glow::Context,
    header: &str,
    vertex: &str,
    fragment: &str,
) -> Result<glow::Program, String> {
    unsafe {
        let program = gl.create_program()?;
        let mut shaders = Vec::new();
        for (stage, source) in [
            (glow::VERTEX_SHADER, vertex),
            (glow::FRAGMENT_SHADER, fragment),
        ] {
            let shader = gl.create_shader(stage)?;
            gl.shader_source(shader, &format!("{header}{source}"));
            gl.compile_shader(shader);
            if !gl.get_shader_compile_status(shader) {
                let log = gl.get_shader_info_log(shader);
                return Err(format!("a shader did not compile: {log}"));
            }
            gl.attach_shader(program, shader);
            shaders.push(shader);
        }
        gl.link_program(program);
        for shader in shaders {
            gl.detach_shader(program, shader);
            gl.delete_shader(shader);
        }
        if !gl.get_program_link_status(program) {
            let log = gl.get_program_info_log(program);
            return Err(format!("a shader did not link: {log}"));
        }
        // which unit each sampler reads never changes
        gl.use_program(Some(program));
        for (name, unit) in [
            ("u_tex", 0),
            ("u_mask", 1),
            ("u_noise", 2),
            ("u_picture", 2),
        ] {
            let at = gl.get_uniform_location(program, name);
            gl.uniform_1_i32(at.as_ref(), unit);
        }
        Ok(program)
    }
}

/// A new texture, left bound to the active unit.
unsafe fn texture(gl: &glow::Context, shrink: u32, wrap: u32) -> Result<glow::Texture, String> {
    unsafe {
        let t = gl.create_texture()?;
        gl.bind_texture(glow::TEXTURE_2D, Some(t));
        for (name, value) in [
            (glow::TEXTURE_MIN_FILTER, shrink),
            (glow::TEXTURE_MAG_FILTER, glow::LINEAR),
            (glow::TEXTURE_WRAP_S, wrap),
            (glow::TEXTURE_WRAP_T, wrap),
        ] {
            gl.tex_parameter_i32(glow::TEXTURE_2D, name, value as i32);
        }
        Ok(t)
    }
}

/// Room, and perhaps pixels, for the bound texture.
unsafe fn storage(gl: &glow::Context, inner: u32, w: i32, h: i32, pixels: Option<&[u8]>) {
    let (format, kind) = match inner {
        glow::R8 => (glow::RED, glow::UNSIGNED_BYTE),
        glow::RGB10_A2 => (glow::RGBA, glow::UNSIGNED_INT_2_10_10_10_REV),
        _ => (glow::RGBA, glow::UNSIGNED_BYTE),
    };
    unsafe {
        gl.tex_image_2d(
            glow::TEXTURE_2D,
            0,
            inner as i32,
            w,
            h,
            0,
            format,
            kind,
            glow::PixelUnpackData::Slice(pixels),
        );
    }
}

/// What is changed here and egui, or whatever else draws, may count on.
struct Saved {
    draw: Option<glow::Framebuffer>,
    read: Option<glow::Framebuffer>,
    viewport: [i32; 4],
    program: Option<glow::Program>,
    vao: Option<glow::VertexArray>,
    active: u32,
    textures: [Option<glow::Texture>; 3],
    scissor: bool,
    blend: bool,
    depth: bool,
    cull: bool,
    funcs: [u32; 4],
    equations: [u32; 2],
}

impl Saved {
    unsafe fn take(gl: &glow::Context) -> Self {
        unsafe {
            let int = |name| gl.get_parameter_i32(name) as u32;
            let mut viewport = [0; 4];
            gl.get_parameter_i32_slice(glow::VIEWPORT, &mut viewport);
            let active = int(glow::ACTIVE_TEXTURE);
            let textures = [0, 1, 2].map(|unit| {
                gl.active_texture(glow::TEXTURE0 + unit);
                gl.get_parameter_texture(glow::TEXTURE_BINDING_2D)
            });
            gl.active_texture(active);
            Self {
                draw: gl.get_parameter_framebuffer(glow::DRAW_FRAMEBUFFER_BINDING),
                read: gl.get_parameter_framebuffer(glow::READ_FRAMEBUFFER_BINDING),
                viewport,
                program: gl.get_parameter_program(glow::CURRENT_PROGRAM),
                vao: gl.get_parameter_vertex_array(glow::VERTEX_ARRAY_BINDING),
                active,
                textures,
                scissor: gl.is_enabled(glow::SCISSOR_TEST),
                blend: gl.is_enabled(glow::BLEND),
                depth: gl.is_enabled(glow::DEPTH_TEST),
                cull: gl.is_enabled(glow::CULL_FACE),
                funcs: [
                    int(glow::BLEND_SRC_RGB),
                    int(glow::BLEND_DST_RGB),
                    int(glow::BLEND_SRC_ALPHA),
                    int(glow::BLEND_DST_ALPHA),
                ],
                equations: [
                    int(glow::BLEND_EQUATION_RGB),
                    int(glow::BLEND_EQUATION_ALPHA),
                ],
            }
        }
    }

    unsafe fn restore(&self, gl: &glow::Context) {
        unsafe {
            gl.bind_framebuffer(glow::DRAW_FRAMEBUFFER, self.draw);
            gl.bind_framebuffer(glow::READ_FRAMEBUFFER, self.read);
            let [x, y, w, h] = self.viewport;
            gl.viewport(x, y, w, h);
            gl.use_program(self.program);
            gl.bind_vertex_array(self.vao);
            for (unit, texture) in (0..).zip(self.textures) {
                gl.active_texture(glow::TEXTURE0 + unit);
                gl.bind_texture(glow::TEXTURE_2D, texture);
            }
            gl.active_texture(self.active);
            for (on, what) in [
                (self.scissor, glow::SCISSOR_TEST),
                (self.blend, glow::BLEND),
                (self.depth, glow::DEPTH_TEST),
                (self.cull, glow::CULL_FACE),
            ] {
                if on {
                    gl.enable(what);
                } else {
                    gl.disable(what);
                }
            }
            let [a, b, c, d] = self.funcs;
            gl.blend_func_separate(a, b, c, d);
            gl.blend_equation_separate(self.equations[0], self.equations[1]);
        }
    }
}

#[cfg(all(test, target_os = "linux"))]
mod tests {
    //! These need a graphics card and Mesa or another EGL, so they are ignored by default:
    //! `cargo test --bin skratch motion_gl -- --ignored --test-threads=1`. No window is opened.
    //! `pictures` also wants SKRATCH_COVER (a picture) and SKRATCH_OUT (a folder for the PNGs).
    use super::*;
    use skratch::motion::*;
    use std::ffi::{CStr, c_char, c_void};

    unsafe extern "C" {
        fn dlopen(file: *const c_char, mode: i32) -> *mut c_void;
        fn dlsym(library: *mut c_void, name: *const c_char) -> *mut c_void;
    }

    /// A context with no window or surface, current on this thread.
    fn context(es: bool) -> Arc<glow::Context> {
        type Ptr = *mut c_void;
        unsafe {
            let egl = dlopen(c"libEGL.so.1".as_ptr(), 2);
            assert!(!egl.is_null(), "no libEGL");
            macro_rules! load {
                ($name:literal, $type:ty) => {{
                    let at = dlsym(egl, $name.as_ptr());
                    assert!(!at.is_null());
                    std::mem::transmute::<Ptr, $type>(at)
                }};
            }
            let display = load!(
                c"eglGetPlatformDisplay",
                unsafe extern "C" fn(u32, Ptr, *const isize) -> Ptr
            )(0x31DD, std::ptr::null_mut(), std::ptr::null());
            let initialize = load!(
                c"eglInitialize",
                unsafe extern "C" fn(Ptr, *mut i32, *mut i32) -> u32
            );
            assert!(initialize(display, std::ptr::null_mut(), std::ptr::null_mut()) == 1);
            let bind = load!(c"eglBindAPI", unsafe extern "C" fn(u32) -> u32);
            assert!(bind(if es { 0x30A0 } else { 0x30A2 }) == 1);
            // version 3.0 of ES, or 3.3 core of the desktop's
            let attributes: &[i32] = if es {
                &[0x3098, 3, 0x30FB, 0, 0x3038]
            } else {
                &[0x3098, 3, 0x30FB, 3, 0x30FD, 1, 0x3038]
            };
            let null = std::ptr::null_mut();
            let context = load!(
                c"eglCreateContext",
                unsafe extern "C" fn(Ptr, Ptr, Ptr, *const i32) -> Ptr
            )(display, null, null, attributes.as_ptr());
            assert!(!context.is_null(), "no context");
            let current = load!(
                c"eglMakeCurrent",
                unsafe extern "C" fn(Ptr, Ptr, Ptr, Ptr) -> u32
            );
            assert!(current(display, null, null, context) == 1);
            let address = load!(
                c"eglGetProcAddress",
                unsafe extern "C" fn(*const c_char) -> Ptr
            );
            Arc::new(glow::Context::from_loader_function_cstr(|name: &CStr| {
                address(name.as_ptr())
            }))
        }
    }

    fn pixels(core: &Core) -> Vec<u8> {
        let mut out = Vec::new();
        core.read(&mut out);
        assert_eq!(unsafe { core.gl.get_error() }, glow::NO_ERROR);
        out
    }

    fn mask(id: u32, inside: impl Fn(usize, usize) -> bool) -> Mask {
        let shaped = (0..MASK_SIDE * MASK_SIDE)
            .map(|i| 255 * u8::from(inside(i % MASK_SIDE, i / MASK_SIDE)))
            .collect();
        Mask {
            id,
            shaped: Arc::new(shaped),
            ..Mask::default()
        }
    }

    fn kinds() -> Vec<(&'static str, Kind)> {
        vec![
            ("bloom", Kind::Bloom(Bloom::default())),
            ("glow", Kind::Glow(Glow::default())),
            ("particles", Kind::Particles(Particles::default())),
            ("rain", Kind::Rain(Rain::default())),
            ("snow", Kind::Snow(Snow::default())),
            ("embers", Kind::Embers(Embers::default())),
            ("dust", Kind::Dust(Dust::default())),
            ("fog", Kind::Fog(Fog::default())),
            ("sway", Kind::Sway(Sway::default())),
        ]
    }

    fn one(kind: Kind, mask: Option<&Mask>) -> Motion {
        Motion {
            masks: mask.cloned().into_iter().collect(),
            effects: vec![Effect {
                on: true,
                mask: mask.map(|m| m.id),
                filter: None,
                beat: 0.5,
                kind,
            }],
            ..Motion::default()
        }
    }

    /// The largest difference in any channel, over the pixels `of` chooses.
    fn apart(a: &[u8], b: &[u8], of: impl Fn(usize) -> bool) -> u8 {
        a.iter()
            .zip(b)
            .enumerate()
            .filter(|(i, _)| of(i / 4))
            .map(|(_, (a, b))| a.abs_diff(*b))
            .max()
            .unwrap_or(0)
    }

    #[test]
    #[ignore = "needs a graphics card"]
    fn draws_as_promised() {
        const SIDE: u32 = 256;
        let cover = Arc::new(egui::ColorImage::new(
            [256, 256],
            (0..256 * 256)
                .map(|i| {
                    let (x, y) = (i % 256, i / 256);
                    let bright = if (x / 32 + y / 32) % 2 == 0 { 230 } else { 30 };
                    egui::Color32::from_rgb(x as u8, y as u8, bright)
                })
                .collect(),
        ));
        for es in [false, true] {
            let gl = context(es);
            let mut core = Core::new(gl.clone()).unwrap();
            let still: Vec<u8> = cover.pixels.iter().flat_map(|c| c.to_array()).collect();
            core.render(&cover, &Motion::default(), SIDE, 3.0, 1.0);
            assert!(
                apart(&pixels(&core), &still, |_| true) <= 1,
                "cover, es {es}"
            );

            // an effect whose mask is gone is not drawn
            let mut lost = one(Kind::Fog(Fog::default()), None);
            lost.effects[0].mask = Some(9);
            core.render(&cover, &lost, SIDE, 3.0, 1.0);
            assert!(apart(&pixels(&core), &still, |_| true) <= 1);

            let left = mask(1, |x, _| x < MASK_SIDE / 2);
            for (name, kind) in kinds() {
                core.render(&cover, &one(kind.clone(), Some(&left)), SIDE, 40.0, 0.0);
                let got = pixels(&core);
                assert!(apart(&got, &still, |_| true) > 3, "{name} draws nothing");
                assert!(got.chunks(4).all(|p| p[3] == 255), "{name} is not opaque");
                if !matches!(kind, Kind::Bloom(_) | Kind::Glow(_)) {
                    let right = |i: usize| i % SIDE as usize > SIDE as usize / 2 + 1;
                    assert!(apart(&got, &still, right) <= 1, "{name} leaves its mask");
                }
                // nothing jumps where the time wraps, at once or after hours
                for at in [PERIOD, PERIOD * 40.0, 37.0 * 3600.0] {
                    let motion = one(kind.clone(), None);
                    core.render(&cover, &motion, SIDE, at - 1e-5, 0.0);
                    let a = pixels(&core);
                    core.render(&cover, &motion, SIDE, at + 1e-5, 0.0);
                    let jump = apart(&a, &pixels(&core), |_| true);
                    assert!(jump <= 6, "{name} jumps by {jump} at {at}, es {es}");
                }
            }
            // coloured light shows on white, where there is no room to add any, and with the beat
            let white = Arc::new(egui::ColorImage::filled([64, 64], egui::Color32::WHITE));
            let red = Bloom {
                color: [255, 0, 0],
                pulse: 0.0,
                ..Bloom::default()
            };
            let mut motion = one(Kind::Bloom(red), Some(&left));
            motion.effects[0].beat = 1.0;
            let mut green = |beat| {
                core.render(&white, &motion, SIDE, 0.0, beat);
                // just outside the mask
                pixels(&core)[((SIDE / 2 * SIDE + SIDE / 2 + 4) * 4) as usize..][..2].to_vec()
            };
            let (quiet, loud) = (green(0.0), green(1.0));
            assert!(
                quiet[0] > 250 && loud[0] > 250,
                "{quiet:?} {loud:?}, es {es}"
            );
            assert!(
                loud[1] < 180 && loud[1] + 30 < quiet[1],
                "{quiet:?} {loud:?}, es {es}"
            );
            // a dark red blooms at the usual threshold, alone or picked beside something white
            for white in [false, true] {
                let dark = Arc::new(egui::ColorImage::new(
                    [64, 64],
                    (0..64 * 64)
                        .map(|i| match i % 64 {
                            40.. if white => egui::Color32::WHITE,
                            _ => egui::Color32::from_rgb(150, 0, 0),
                        })
                        .collect(),
                ));
                let bloom = Bloom {
                    threshold: 0.58,
                    ..Bloom::default()
                };
                let mut area = mask(1, |_, _| true);
                area.color = white.then_some([150, 0, 0]);
                core.render(&dark, &one(Kind::Bloom(bloom), Some(&area)), SIDE, 0.0, 0.5);
                let red = pixels(&core)[((SIDE / 2 * SIDE + SIDE / 4) * 4) as usize];
                assert!(red > 180, "{red}, white {white}, es {es}");
            }
            // every effect at once, two of them swaying, and a change of size
            let mut all = Motion::default();
            for (_, kind) in kinds().into_iter().chain(kinds().pop()) {
                all.effects.push(one(kind, None).effects.remove(0));
            }
            for side in [SIDE, 100, 513] {
                core.render(&cover, &all, side, 12.0, 1.0);
                assert_eq!(pixels(&core).len(), (side * side * 4) as usize);
            }
            unsafe {
                // what egui might have set is as it was afterwards
                gl.enable(glow::SCISSOR_TEST);
                gl.viewport(3, 4, 5, 6);
                let before = Saved::take(&gl);
                core.render(&cover, &all, SIDE, 13.0, 1.0);
                let after = Saved::take(&gl);
                assert_eq!(after.viewport, before.viewport);
                assert!(after.scissor && after.program == before.program);
                assert!(after.draw == before.draw && after.vao == before.vao);
                assert!(after.textures == before.textures && after.active == before.active);
                assert_eq!(gl.get_error(), glow::NO_ERROR);
            }
            core.destroy();
            core.destroy();
            unsafe { assert_eq!(gl.get_error(), glow::NO_ERROR) };
        }
    }

    #[test]
    #[ignore = "needs a graphics card, SKRATCH_COVER and SKRATCH_OUT"]
    fn pictures() {
        let (Ok(cover), Ok(out)) = (std::env::var("SKRATCH_COVER"), std::env::var("SKRATCH_OUT"))
        else {
            return;
        };
        let image = image::open(cover).unwrap().to_rgba8();
        let cover = Arc::new(egui::ColorImage::from_rgba_unmultiplied(
            [image.width() as usize, image.height() as usize],
            &image,
        ));
        let gl = context(false);
        let mut core = Core::new(gl.clone()).unwrap();
        const SIDE: u32 = 800;
        let save = |core: &Core, name: &str| {
            image::RgbaImage::from_raw(SIDE, SIDE, pixels(core))
                .unwrap()
                .save(format!("{out}/{name}.png"))
                .unwrap();
        };
        core.render(&cover, &Motion::default(), SIDE, 0.0, 0.0);
        save(&core, "still");
        let timed = |core: &mut Core, motion: &Motion| {
            let start = std::time::Instant::now();
            core.render(&cover, motion, SIDE, 1.0, 0.0);
            unsafe { gl.finish() };
            let first = start.elapsed().as_secs_f64() * 1e3;
            let start = std::time::Instant::now();
            for i in 0..300 {
                core.render(&cover, motion, SIDE, 1.0 + f64::from(i) / 60.0, 0.3);
                unsafe { gl.finish() };
            }
            let frame = start.elapsed().as_secs_f64() * 1e3 / 300.0;
            (first, frame)
        };
        let mut all = Motion::default();
        for (name, kind) in kinds() {
            all.effects.push(one(kind.clone(), None).effects.remove(0));
            let motion = one(kind, None);
            let (first, frame) = timed(&mut core, &motion);
            println!("{name}: first {first:.2} ms, then {frame:.3} ms a frame");
            for (tag, time) in [("a", 100.0), ("b", 100.25), ("c", 5.0 * 3600.0 + 7.0)] {
                core.render(&cover, &motion, SIDE, time, 0.0);
                save(&core, &format!("{name}-{tag}"));
            }
        }
        let (first, frame) = timed(&mut core, &all);
        println!("all nine: first {first:.2} ms, then {frame:.3} ms a frame");
        core.render(&cover, &all, SIDE, 100.0, 0.0);
        save(&core, "all-a");
        // a round mask, to see the edges: glow reaching past it, bloom and fog held by it
        let half = MASK_SIDE as f32 / 2.0;
        let round = mask(1, |x, y| {
            (x as f32 - half).hypot(y as f32 - half) < half * 0.5
        });
        for (name, kind) in kinds() {
            if matches!(name, "glow" | "bloom" | "fog" | "sway" | "snow") {
                core.render(&cover, &one(kind, Some(&round)), SIDE, 100.0, 0.0);
                save(&core, &format!("round-{name}"));
            }
        }
        core.destroy();
    }
}
