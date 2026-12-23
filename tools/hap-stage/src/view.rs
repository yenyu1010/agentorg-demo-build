//! 3D 舞台與平面檢視的繪製（OpenGL）。HAP 材質直接交給顯示卡，不經 CPU 還原。
use crate::hap::Tex;
use crate::player::Picture;
use crate::stage::{Screen, View};
use glow::HasContext;
use std::sync::Arc;

pub type M4 = [f32; 16]; // column-major
pub type V3 = [f32; 3];
pub fn dot(a: V3, b: V3) -> f32 { a[0] * b[0] + a[1] * b[1] + a[2] * b[2] }
pub fn mad(a: V3, b: V3, k: f32) -> V3 { [a[0] + b[0] * k, a[1] + b[1] * k, a[2] + b[2] * k] }

pub fn add(a: V3, b: V3) -> V3 { mad(a, b, 1.) }
pub fn sub(a: V3, b: V3) -> V3 { mad(a, b, -1.) }
pub fn cross(a: V3, b: V3) -> V3 { [a[1] * b[2] - a[2] * b[1], a[2] * b[0] - a[0] * b[2], a[0] * b[1] - a[1] * b[0]] }
pub fn norm(a: V3) -> V3 { let l = dot(a, a).sqrt(); if l > 1e-12 { a.map(|x| x / l) } else { [0.; 3] } }

/// 射線打到的最近零件
pub fn pick(pieces: &[Vec<f32>], eye: V3, dir: V3, on: impl Fn(usize) -> bool) -> Option<usize> {
    let mut best = (f32::MAX, None);
    for (i, v) in pieces.iter().enumerate().filter(|x| on(x.0)) {
        for t in v.chunks_exact(15) {
            let a = [t[0], t[1], t[2]];
            let (e, f) = (sub([t[5], t[6], t[7]], a), sub([t[10], t[11], t[12]], a));
            let h = cross(dir, f);
            let d = dot(e, h);
            if d.abs() < 1e-9 { continue }
            let s = sub(eye, a);
            let (u, q) = (dot(s, h) / d, cross(s, e));
            let (w, z) = (dot(dir, q) / d, dot(f, q) / d);
            // 重疊的面（例如地屏與貼在上面的佈景）取先出現的
            if u >= 0. && w >= 0. && u + w <= 1. && z > 0. && z < best.0 - 1e-3 { best = (z, Some(i)) }
        }
    }
    best.1
}

#[derive(Clone, Copy)]
pub struct Camera { pub yaw: f32, pub pitch: f32, pub dist: f32, pub at: V3 }

impl Camera {
    pub fn of(v: &View) -> Camera { Camera { yaw: v.yaw, pitch: v.pitch, dist: v.dist, at: v.at } }
    pub fn view(&self, name: &str) -> View { View { name: name.into(), yaw: self.yaw, pitch: self.pitch, dist: self.dist, at: self.at } }
    /// 畫面上一點（0–1）的射線
    pub fn ray(&self, x: f32, y: f32, aspect: f32) -> (V3, V3) {
        let ((r, u, b), k) = (self.axes(), 20f32.to_radians().tan());
        (mad(self.at, b, self.dist), norm(mad(mad(b.map(|v| -v), r, (x * 2. - 1.) * k * aspect), u, (1. - y * 2.) * k)))
    }
    /// 回傳 (右, 上, 朝向鏡頭)
    pub fn axes(&self) -> (V3, V3, V3) {
        let ((sy, cy), (sp, cp)) = (self.yaw.to_radians().sin_cos(), self.pitch.to_radians().sin_cos());
        ([cy, 0., -sy], [-sy * sp, cp, -cy * sp], [sy * cp, sp, cy * cp])
    }
    pub fn matrix(&self, aspect: f32) -> M4 {
        let (r, u, b) = self.axes();
        let eye = mad(self.at, b, self.dist);
        let (f, n, z) = (1. / 20f32.to_radians().tan(), (self.dist * 0.006).clamp(0.02, 1.), (self.dist * 4.).max(600.));
        let (p, q) = ((z + n) / (n - z), 2. * z * n / (n - z));
        let mut m = [0.; 16];
        for i in 0..3 {
            m[i * 4] = r[i] * f / aspect;
            m[i * 4 + 1] = u[i] * f;
            m[i * 4 + 2] = b[i] * p;
            m[i * 4 + 3] = -b[i];
        }
        m[12] = -dot(r, eye) * f / aspect;
        m[13] = -dot(u, eye) * f;
        m[14] = -dot(b, eye) * p + q;
        m[15] = dot(b, eye);
        m
    }
}

pub fn project(m: &M4, p: V3) -> Option<(f32, f32)> {
    let g = |i: usize| m[i] * p[0] + m[i + 4] * p[1] + m[i + 8] * p[2] + m[i + 12];
    let w = g(3);
    (w > 0.).then(|| ((g(0) / w + 1.) / 2., (1. - g(1) / w) / 2.))
}

/// 平面檢視：依寬度逐列排放全部螢幕。回傳每個螢幕的 (x, y, w, h) 與總大小。
pub fn flat_layout(screens: &[Screen]) -> (Vec<[f32; 4]>, [f32; 2]) {
    let mut order: Vec<usize> = (0..screens.len()).collect();
    order.sort_by_key(|&i| std::cmp::Reverse(screens[i].height));
    let area: f32 = screens.iter().map(|s| s.width as f32 * s.height as f32).sum();
    let widest = screens.iter().map(|s| s.width).max().unwrap_or(1) as f32;
    let (limit, gap) = ((area * 2.2).sqrt().max(widest), 120.);
    let (mut x, mut y, mut row, mut w) = (0f32, 0f32, 0f32, 0f32);
    let mut out = vec![[0.; 4]; screens.len()];
    for i in order {
        let (sw, sh) = (screens[i].width as f32, screens[i].height as f32);
        if x > 0. && x + sw > limit { x = 0.; y += row + gap; row = 0. }
        out[i] = [x, y, sw, sh];
        x += sw + gap;
        row = row.max(sh);
        w = w.max(x - gap);
    }
    (out, [w, y + row])
}

pub fn flat_matrix(size: [f32; 2], aspect: f32) -> M4 {
    let k = 1.88 / (size[0] / aspect).max(size[1]);
    let mut m = [0.; 16];
    m[0] = k / aspect;
    m[5] = -k;
    m[10] = -1.;
    m[12] = -size[0] / 2. * k / aspect;
    m[13] = size[1] / 2. * k;
    m[15] = 1.;
    m
}

const VS: &str = "#version 330 core
layout(location=0) in vec3 pos; layout(location=1) in vec2 tex; uniform mat4 vp; out vec2 uv; out vec3 wp;
void main(){ uv=tex; wp=pos; gl_Position=vp*vec4(pos,1); }";
const FS: &str = "#version 330 core
in vec2 uv; in vec3 wp; out vec4 o; uniform sampler2D a,b; uniform int mode; uniform vec2 crop; uniform vec3 tint; uniform float mixk; uniform vec4 color;
vec3 pick(vec2 p){
  p=clamp(p,vec2(0),vec2(1))*crop; vec4 t=textureLod(a,p,0.);
  if(mode==3||mode==4){ float s=t.z*255./8.+1.; float co=(t.x-.50196078)/s, cg=(t.y-.50196078)/s; t=vec4(t.w+co-cg,t.w+cg,t.w-co-cg,1); }
  if(mode==4) t.a=textureLod(b,p,0.).r;
  if(mode==2) t.a=1.; // 顏色已乘過 Alpha
  if(mode==5) t=vec4(t.rrr,1);
  return clamp(t.rgb,0.,1.)*t.a;
}
float box(vec2 p, vec2 a, vec2 b){ return step(a.x,p.x)*step(p.x,b.x)*step(a.y,p.y)*step(p.y,b.y); }
// 後台用的方向圖：上緣白線、左緣黃線、往上的箭頭與右上角的方塊
vec3 chart(vec2 p, vec3 c){
  c*=mod(floor(p.x*8.)+floor(p.y*8.),2.)<1.?1.:.72;
  vec2 q=p-vec2(.5);
  float a=step(abs(q.x),(q.y+.3)*.7)*step(-.3,q.y)*step(q.y,-.02)+box(p,vec2(.44,.48),vec2(.56,.8))+box(p,vec2(.8,.08),vec2(.92,.2));
  c=mix(c,vec3(1),clamp(a,0.,1.));
  if(p.x<.03) c=vec3(1,.85,.1);
  if(p.y<.04) c=vec3(1);
  return c;
}
void main(){
  if(mode==-1){ o=color; return; }
  if(mode==-2){ vec3 n=normalize(cross(dFdx(wp),dFdy(wp))); o=vec4(color.rgb*(.55+.45*abs(dot(n,normalize(vec3(.4,.8,.5))))),1); return; }
  if(mode==6){ o=vec4(gl_FrontFacing?mix(chart(uv,color.rgb),vec3(1,.45,.1),mixk):vec3(.1)+mixk*vec3(.4,.15,0),1); return; }
  if(!gl_FrontFacing){ o=vec4(vec3(.055),1); return; }
  vec3 c=vec3(.13,.135,.15);
  if(mode>0){
    // 大螢幕縮小顯示時做多點取樣，避免閃爍鋸齒
    vec2 dx=dFdx(uv), dy=dFdy(uv), sz=vec2(textureSize(a,0));
    int n=int(clamp(ceil(max(length(dx*sz),length(dy*sz))/2.),1.,4.)); c=vec3(0);
    for(int i=0;i<n;i++) for(int j=0;j<n;j++) c+=pick(uv+dx*((float(i)+.5)/float(n)-.5)+dy*((float(j)+.5)/float(n)-.5));
    c/=float(n*n);
  }
  o=vec4(mix(c,tint,mixk),1);
}";

struct Texture { id: glow::Texture, kind: Tex, size: (u32, u32), crop: (f32, f32) }
struct Mesh { vao: glow::VertexArray, buf: glow::Buffer, n: i32 }

pub struct Renderer {
    prog: glow::Program,
    solid: Vec<Mesh>,
    flat: Vec<Mesh>,
    grid: Mesh,
    body: Mesh, // 升起的台身
    edit: Vec<Mesh>, // 後台：每個零件
    tex: Vec<Vec<Texture>>,
    guides: Vec<glow::Texture>, // 後台：每張 output 圖
    pub error: Option<String>,
    pub upload_ms: f32, // 最近一次換格的上傳時間
}

fn mesh(gl: &glow::Context, v: &[f32]) -> Mesh {
    unsafe {
        let (vao, buf) = (gl.create_vertex_array().unwrap(), gl.create_buffer().unwrap());
        gl.bind_vertex_array(Some(vao));
        gl.bind_buffer(glow::ARRAY_BUFFER, Some(buf));
        let bytes: Vec<u8> = v.iter().flat_map(|x| x.to_ne_bytes()).collect();
        gl.buffer_data_u8_slice(glow::ARRAY_BUFFER, &bytes, glow::STATIC_DRAW);
        gl.enable_vertex_attrib_array(0);
        gl.vertex_attrib_pointer_f32(0, 3, glow::FLOAT, false, 20, 0);
        gl.enable_vertex_attrib_array(1);
        gl.vertex_attrib_pointer_f32(1, 2, glow::FLOAT, false, 20, 12);
        gl.bind_vertex_array(None);
        Mesh { vao, buf, n: (v.len() / 5) as i32 }
    }
}

pub struct Item { pub on: bool, pub alert: bool }
pub struct Scene { pub vp: M4, pub flat: bool, pub items: Vec<Item>, pub uploads: Vec<(usize, Arc<Picture>)>, pub clear: Vec<usize>, pub edit: Option<Vec<EditItem>>, pub guides: Option<Vec<(u32, u32, Vec<u8>)>>, pub shot: Option<crate::export::Shot> }
/// 後台裡一個零件的畫法
pub struct EditItem { pub on: bool, pub screen: i32, pub selected: bool, pub mark: bool, pub guide: Option<usize> }

impl Renderer {
    pub fn new(gl: &glow::Context) -> Result<Renderer, String> {
        unsafe {
            if !gl.supported_extensions().contains("GL_EXT_texture_compression_s3tc") {
                return Err("顯示卡不支援 HAP 材質（S3TC），請更新顯示卡驅動程式".into());
            }
            let prog = gl.create_program()?;
            for (t, s) in [(glow::VERTEX_SHADER, VS), (glow::FRAGMENT_SHADER, FS)] {
                let sh = gl.create_shader(t)?;
                gl.shader_source(sh, s);
                gl.compile_shader(sh);
                if !gl.get_shader_compile_status(sh) { return Err(gl.get_shader_info_log(sh)) }
                gl.attach_shader(prog, sh);
            }
            gl.link_program(prog);
            if !gl.get_program_link_status(prog) { return Err(gl.get_program_info_log(prog)) }
            let mut g = vec![];
            for i in -12..=12 {
                let k = i as f32 * 5.;
                for p in [[k, -60.], [k, 60.], [-60., k], [60., k]] { g.extend([p[0], 0., p[1], 0., 0.]) }
            }
            Ok(Renderer { prog, solid: vec![], flat: vec![], grid: mesh(gl, &g), body: mesh(gl, &[]), edit: vec![], tex: vec![], guides: vec![], error: None, upload_ms: 0. })
        }
    }

    pub fn set_stage(&mut self, gl: &glow::Context, screens: &[Screen]) {
        unsafe {
            for m in self.flat.drain(..) { gl.delete_vertex_array(m.vao); gl.delete_buffer(m.buf) }
            for i in 0..self.tex.len() { self.clear(gl, i) }
        }
        self.flat = flat_layout(screens).0.iter().map(|&[x, y, w, h]| {
            let p = |u: f32, v: f32| [x + w * u, y + h * v, 0., u, v];
            mesh(gl, &[p(0., 0.), p(0., 1.), p(1., 1.), p(0., 0.), p(1., 1.), p(1., 0.)].concat())
        }).collect();
        self.tex = screens.iter().map(|_| vec![]).collect();
    }

    pub fn set_pose(&mut self, gl: &glow::Context, screens: &[Vec<f32>], body: &[f32]) {
        let old = std::mem::replace(&mut self.body, mesh(gl, body));
        for m in self.solid.drain(..).chain([old]) { unsafe { gl.delete_vertex_array(m.vao); gl.delete_buffer(m.buf) } }
        self.solid = screens.iter().map(|s| mesh(gl, s)).collect();
    }

    pub fn set_edit(&mut self, gl: &glow::Context, pieces: &[Vec<f32>]) {
        for m in self.edit.drain(..) { unsafe { gl.delete_vertex_array(m.vao); gl.delete_buffer(m.buf) } }
        self.edit = pieces.iter().map(|s| mesh(gl, s)).collect();
    }

    fn clear(&mut self, gl: &glow::Context, i: usize) {
        for t in self.tex[i].drain(..) { unsafe { gl.delete_texture(t.id) } }
    }

    fn upload(&mut self, gl: &glow::Context, i: usize, pic: &Picture) {
        let (w, h) = pic.size;
        let same = self.tex[i].len() == pic.planes.len() && self.tex[i].iter().zip(&pic.planes).all(|(t, p)| t.kind == p.0 && t.size == (w, h));
        if !same { self.clear(gl, i) }
        for t in &mut self.tex[i] { t.crop = pic.crop }
        for (k, (kind, data)) in pic.planes.iter().enumerate() {
            let pixels = *kind == Tex::Rgba;
            let fmt = match kind {
                Tex::Dxt1 => glow::COMPRESSED_RGB_S3TC_DXT1_EXT,
                Tex::Dxt5 | Tex::Dxt4 | Tex::YCoCg => glow::COMPRESSED_RGBA_S3TC_DXT5_EXT,
                Tex::Alpha => glow::COMPRESSED_RED_RGTC1,
                Tex::Bc7 => glow::COMPRESSED_RGBA_BPTC_UNORM,
                Tex::Rgba => glow::RGBA8,
            };
            unsafe {
                if !same {
                    let id = gl.create_texture().unwrap();
                    gl.bind_texture(glow::TEXTURE_2D, Some(id));
                    for (p, v) in [(glow::TEXTURE_MIN_FILTER, glow::LINEAR), (glow::TEXTURE_MAG_FILTER, glow::LINEAR), (glow::TEXTURE_WRAP_S, glow::CLAMP_TO_EDGE), (glow::TEXTURE_WRAP_T, glow::CLAMP_TO_EDGE), (glow::TEXTURE_MAX_LEVEL, 0)] {
                        gl.tex_parameter_i32(glow::TEXTURE_2D, p, v as i32);
                    }
                    if pixels { gl.tex_image_2d(glow::TEXTURE_2D, 0, fmt as i32, w as i32, h as i32, 0, glow::RGBA, glow::UNSIGNED_BYTE, glow::PixelUnpackData::Slice(Some(data))) }
                    else { gl.compressed_tex_image_2d(glow::TEXTURE_2D, 0, fmt as i32, w as i32, h as i32, 0, data.len() as i32, data) }
                    self.tex[i].push(Texture { id, kind: *kind, size: (w, h), crop: pic.crop });
                } else {
                    gl.bind_texture(glow::TEXTURE_2D, Some(self.tex[i][k].id));
                    if pixels { gl.tex_sub_image_2d(glow::TEXTURE_2D, 0, 0, 0, w as i32, h as i32, glow::RGBA, glow::UNSIGNED_BYTE, glow::PixelUnpackData::Slice(Some(data))) }
                    else { gl.compressed_tex_sub_image_2d(glow::TEXTURE_2D, 0, 0, 0, w as i32, h as i32, fmt, glow::CompressedPixelUnpackData::Slice(data)) }
                }
            }
        }
    }

    fn set_guides(&mut self, gl: &glow::Context, g: &[(u32, u32, Vec<u8>)]) {
        for t in self.guides.drain(..) { unsafe { gl.delete_texture(t) } }
        for (w, h, d) in g {
            unsafe {
                let id = gl.create_texture().unwrap();
                gl.bind_texture(glow::TEXTURE_2D, Some(id));
                for (p, v) in [(glow::TEXTURE_MIN_FILTER, glow::LINEAR), (glow::TEXTURE_MAG_FILTER, glow::LINEAR), (glow::TEXTURE_WRAP_S, glow::CLAMP_TO_EDGE), (glow::TEXTURE_WRAP_T, glow::CLAMP_TO_EDGE), (glow::TEXTURE_MAX_LEVEL, 0)] { gl.tex_parameter_i32(glow::TEXTURE_2D, p, v as i32) }
                gl.pixel_store_i32(glow::UNPACK_ALIGNMENT, 1);
                gl.tex_image_2d(glow::TEXTURE_2D, 0, glow::RGBA8 as i32, *w as i32, *h as i32, 0, glow::RGBA, glow::UNSIGNED_BYTE, glow::PixelUnpackData::Slice(Some(d)));
                self.guides.push(id);
            }
        }
    }

    pub fn paint(&mut self, gl: &glow::Context, s: &Scene) {
        unsafe {
            gl.active_texture(glow::TEXTURE0);
            gl.bind_buffer(glow::PIXEL_UNPACK_BUFFER, None);
            for &i in &s.clear { self.clear(gl, i) }
            while gl.get_error() != glow::NO_ERROR {}
            let t = std::time::Instant::now();
            for (i, p) in &s.uploads { self.upload(gl, *i, p) }
            if !s.uploads.is_empty() {
                self.upload_ms = t.elapsed().as_secs_f32() * 1000.;
                let e = gl.get_error();
                self.error = (e != glow::NO_ERROR).then(|| format!("顯示卡無法載入影像（錯誤 {e:#x}），可能是顯示記憶體不足"));
            }
            if let Some(g) = &s.guides { self.set_guides(gl, g) }
            if let Some(shot) = &s.shot { if let Err(e) = self.shoot(gl, s, shot) { self.error = Some(e) } }
            self.draw(gl, s, &s.vp);
        }
    }

    /// 另外畫一張固定尺寸的畫面，讀回來交給編碼器
    fn shoot(&self, gl: &glow::Context, s: &Scene, shot: &crate::export::Shot) -> Result<(), String> {
        let (w, h) = (shot.w as i32, shot.h as i32);
        unsafe {
            let old = gl.get_parameter_framebuffer(glow::FRAMEBUFFER_BINDING);
            let mut view = [0; 4];
            gl.get_parameter_i32_slice(glow::VIEWPORT, &mut view);
            gl.disable(glow::SCISSOR_TEST);
            let samples = gl.get_parameter_i32(glow::MAX_SAMPLES).min(4);
            let make = |samples: i32, deep: bool| -> Result<(glow::Framebuffer, Vec<glow::Renderbuffer>), String> {
                let f = gl.create_framebuffer()?;
                gl.bind_framebuffer(glow::FRAMEBUFFER, Some(f));
                let mut all = vec![];
                for (kind, at) in [(glow::RGBA8, glow::COLOR_ATTACHMENT0), (glow::DEPTH_COMPONENT24, glow::DEPTH_ATTACHMENT)].into_iter().take(1 + deep as usize) {
                    let r = gl.create_renderbuffer()?;
                    gl.bind_renderbuffer(glow::RENDERBUFFER, Some(r));
                    gl.renderbuffer_storage_multisample(glow::RENDERBUFFER, samples, kind, w, h);
                    gl.framebuffer_renderbuffer(glow::FRAMEBUFFER, at, glow::RENDERBUFFER, Some(r));
                    all.push(r);
                }
                if gl.check_framebuffer_status(glow::FRAMEBUFFER) != glow::FRAMEBUFFER_COMPLETE { return Err("顯示卡無法輸出這個尺寸，請選小一點的".into()) }
                Ok((f, all))
            };
            let (a, b) = (make(samples, true)?, make(0, false)?);
            gl.bind_framebuffer(glow::FRAMEBUFFER, Some(a.0));
            gl.viewport(0, 0, w, h);
            self.draw(gl, s, &shot.vp);
            gl.bind_framebuffer(glow::READ_FRAMEBUFFER, Some(a.0));
            gl.bind_framebuffer(glow::DRAW_FRAMEBUFFER, Some(b.0));
            gl.blit_framebuffer(0, 0, w, h, 0, 0, w, h, glow::COLOR_BUFFER_BIT, glow::NEAREST);
            gl.bind_framebuffer(glow::READ_FRAMEBUFFER, Some(b.0));
            gl.bind_buffer(glow::PIXEL_PACK_BUFFER, None);
            gl.pixel_store_i32(glow::PACK_ALIGNMENT, 4);
            let mut px = vec![0u8; (w * h * 4) as usize];
            gl.read_pixels(0, 0, w, h, glow::RGBA, glow::UNSIGNED_BYTE, glow::PixelPackData::Slice(Some(&mut px)));
            for (f, all) in [a, b] { gl.delete_framebuffer(f); for r in all { gl.delete_renderbuffer(r) } }
            gl.bind_framebuffer(glow::FRAMEBUFFER, old);
            gl.viewport(view[0], view[1], view[2], view[3]);
            gl.enable(glow::SCISSOR_TEST);
            shot.waiting.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            let _ = shot.to.send(px);
            shot.taken.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        }
        Ok(())
    }

    fn draw(&self, gl: &glow::Context, s: &Scene, vp: &M4) {
        unsafe {
            gl.enable(glow::DEPTH_TEST);
            gl.depth_func(glow::LEQUAL);
            gl.depth_mask(true);
            gl.disable(glow::BLEND);
            gl.disable(glow::CULL_FACE);
            gl.clear_color(0.03, 0.032, 0.04, 1.);
            gl.clear_depth_f32(1.);
            gl.clear(glow::COLOR_BUFFER_BIT | glow::DEPTH_BUFFER_BIT); // 只作用在 egui 設好的裁切範圍
            gl.use_program(Some(self.prog));
            let loc = |n| gl.get_uniform_location(self.prog, n);
            let (mode, crop, mixk) = (loc("mode"), loc("crop"), loc("mixk"));
            gl.uniform_matrix_4_f32_slice(loc("vp").as_ref(), false, vp);
            gl.uniform_1_i32(loc("a").as_ref(), 0);
            gl.uniform_1_i32(loc("b").as_ref(), 1);
            gl.uniform_3_f32(loc("tint").as_ref(), 1., 0.05, 0.1);
            if !s.flat {
                gl.uniform_1_i32(mode.as_ref(), -1);
                gl.uniform_4_f32(loc("color").as_ref(), 0.12, 0.13, 0.15, 1.);
                gl.bind_vertex_array(Some(self.grid.vao));
                gl.draw_arrays(glow::LINES, 0, self.grid.n);
                if s.edit.is_none() { gl.uniform_1_i32(mode.as_ref(), -2) }
                gl.uniform_4_f32(loc("color").as_ref(), 0.1, 0.105, 0.125, 1.);
                gl.bind_vertex_array(Some(self.body.vao));
                if s.edit.is_none() { gl.draw_arrays(glow::TRIANGLES, 0, self.body.n) }
            }
            for (m, it) in self.edit.iter().zip(s.edit.iter().flatten()) {
                if m.n == 0 || !it.on { continue }
                if let Some(t) = it.guide.and_then(|i| self.guides.get(i)) {
                    gl.uniform_1_i32(mode.as_ref(), 1);
                    gl.uniform_2_f32(crop.as_ref(), 1., 1.);
                    gl.uniform_3_f32(loc("tint").as_ref(), 1., 0.45, 0.1);
                    gl.uniform_1_f32(mixk.as_ref(), if it.selected { 0.6 } else if it.mark { 0.25 } else { 0. });
                    gl.bind_texture(glow::TEXTURE_2D, Some(*t));
                    gl.bind_vertex_array(Some(m.vao));
                    gl.draw_arrays(glow::TRIANGLES, 0, m.n);
                    continue;
                }
                gl.uniform_1_i32(mode.as_ref(), if it.screen >= 0 { 6 } else { -2 });
                let h = it.screen as f32 * 0.38;
                let c = [0., 0.33, 0.67].map(|k| 0.32 + 0.24 * ((h + k) * std::f32::consts::TAU).cos());
                let c = if it.screen >= 0 { c } else if it.selected { [1., 0.45, 0.1] } else if it.mark { [0.6, 0.35, 0.15] } else { [0.42, 0.44, 0.5] };
                gl.uniform_4_f32(loc("color").as_ref(), c[0], c[1], c[2], 1.);
                gl.uniform_1_f32(mixk.as_ref(), if it.selected { 0.65 } else if it.mark { 0.3 } else { 0. });
                gl.bind_vertex_array(Some(m.vao));
                gl.draw_arrays(glow::TRIANGLES, 0, m.n);
            }
            for (i, it) in s.items.iter().enumerate().filter(|_| s.edit.is_none()) {
                let m = if s.flat { &self.flat[i] } else { &self.solid[i] };
                if m.n == 0 { continue }
                let t = &self.tex[i];
                let id = if !it.on || t.is_empty() { 0 } else if t.len() > 1 { 4 } else {
                    match t[0].kind { Tex::YCoCg => 3, Tex::Alpha => 5, Tex::Dxt4 => 2, _ => 1 }
                };
                gl.uniform_1_i32(mode.as_ref(), id);
                let k = t.first().map_or((1., 1.), |t| t.crop);
                gl.uniform_2_f32(crop.as_ref(), k.0, k.1);
                gl.uniform_1_f32(mixk.as_ref(), if it.alert { 0.45 } else { 0. });
                for (k, t) in t.iter().enumerate() {
                    gl.active_texture(glow::TEXTURE0 + k as u32);
                    gl.bind_texture(glow::TEXTURE_2D, Some(t.id));
                }
                gl.bind_vertex_array(Some(m.vao));
                gl.draw_arrays(glow::TRIANGLES, 0, m.n);
            }
            gl.bind_vertex_array(None);
            gl.active_texture(glow::TEXTURE0);
            gl.disable(glow::DEPTH_TEST);
        }
    }
}
