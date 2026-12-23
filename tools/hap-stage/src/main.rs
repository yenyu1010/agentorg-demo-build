#![cfg_attr(all(windows, not(debug_assertions)), windows_subsystem = "windows")]
mod check;
mod ai;
mod auto;
mod canvas;
mod manual;
mod dxv;
mod editor;
mod export;
mod ffmpeg;
mod hap;
mod kit;
mod library;
mod player;
mod proxy;
mod sound;
mod stage;
mod view;

use eframe::egui::{self, Align2, Color32, FontId, Key, RichText};
use hap::Clip;
use player::Player;
use stage::{song_of, Stage};
use std::path::{Path, PathBuf};
use std::sync::atomic::Ordering::Relaxed;
use std::sync::{Arc, Mutex};
use view::{Camera, Item, Renderer, Scene};

const RED: Color32 = Color32::from_rgb(255, 92, 92);
const AMBER: Color32 = Color32::from_rgb(255, 184, 77);
const BLUE: Color32 = Color32::from_rgb(120, 190, 255);
const GREEN: Color32 = Color32::from_rgb(110, 210, 130);

fn threads() -> usize { std::thread::available_parallelism().map_or(4, |n| n.get()).clamp(2, 16) }

fn timecode(n: usize, fps: f64) -> String {
    let s = (n as f64 / fps + 1e-6) as usize;
    let f = n - ((s as f64 * fps - 1e-6).ceil().max(0.) as usize).min(n);
    format!("{:02}:{:02}:{:02}:{f:02}", s / 3600, s / 60 % 60, s % 60)
}

/// 展開資料夾（一層），只留影片
fn movs(paths: &[PathBuf]) -> Vec<PathBuf> {
    let mut v: Vec<PathBuf> = paths.iter().flat_map(|p| {
        if p.is_dir() { std::fs::read_dir(p).into_iter().flatten().flatten().map(|e| e.path()).collect() } else { vec![p.clone()] }
    }).filter(|p| p.extension().is_some_and(|e| ["mov", "mp4", "m4v"].iter().any(|x| e.eq_ignore_ascii_case(x))) && !p.file_name().unwrap().to_string_lossy().starts_with("._")).collect();
    v.sort();
    v
}

/// 一首歌：開啟成功的檔案、錯誤訊息、每個螢幕指派到哪個檔案
#[derive(Default)]
struct Song { clips: Vec<Arc<Clip>>, errors: Vec<String>, assign: Vec<Option<usize>> }

impl Song {
    fn open(stage: &Stage, files: &[PathBuf]) -> Song {
        let mut s = Song { assign: vec![None; stage.screens.len()], ..Default::default() };
        for f in files {
            match Clip::open(f) {
                Ok(c) => s.clips.push(Arc::new(c)),
                Err(e) => s.errors.push(format!("{}：{e}", f.file_name().unwrap_or_default().to_string_lossy())),
            }
        }
        if s.clips.iter().any(|c| c.external()) && !ffmpeg::ready() { s.errors.push("找不到 ffmpeg，無法播放 MP4 和高畫質 DXV。請把它和程式放在同一個資料夾".into()) }
        for (i, c) in s.clips.iter().enumerate() {
            let name = c.path.file_name().unwrap_or_default().to_string_lossy();
            match stage.match_clip(c) {
                None => s.errors.push(format!("{name}：對不到螢幕，請在下方手動指定")),
                // 檔名排序在後的（較新日期或版本）優先
                Some(k) => if let Some(old) = s.assign[k].replace(i) {
                    let old = s.clips[old].path.file_name().unwrap_or_default().to_string_lossy();
                    s.errors.push(format!("{} 有兩個檔案，使用 {name}，略過 {old}", stage.screens[k].name));
                },
            }
        }
        s
    }

    /// 與規範不符的項目
    fn warnings(&self, stage: &Stage, k: usize) -> Vec<String> {
        let Some(c) = self.assign[k].map(|i| &self.clips[i]) else { return vec![] };
        let (s, mut w) = (&stage.screens[k], vec![]);
        if !s.fits(c) { w.push(format!("尺寸 {}×{}，應為 {}×{}", c.width, c.height, s.width, s.height)) }
        if (c.fps - stage.fps).abs() > 0.01 { w.push(format!("{:.2} fps，應為 {}", c.fps, stage.fps)) }
        if c.missing() > 0 { w.push(format!("缺 {} 格", c.missing())) }
        match &c.audio {
            None => w.push("沒有聲音軌，或聲音格式損壞".into()),
            Some(a) => {
                let d = a.seconds - c.total() as f64 / c.fps;
                if d.abs() > 0.1 { w.push(format!("聲音比畫面{} {:.2} 秒", if d > 0. { "長" } else { "短" }, d.abs())) }
            }
        }
        let mut len: Vec<usize> = self.assign.iter().flatten().map(|&i| self.clips[i].total()).collect();
        len.sort();
        let common = len.iter().copied().max_by_key(|n| len.iter().filter(|m| *m == n).count()).unwrap_or(0);
        if c.total() != common { w.push(format!("長度 {} 格，多數為 {common} 格", c.total())) }
        w
    }
}

struct App {
    stage: Stage,
    stage_new: bool,
    lifts: Vec<f32>, // 每座升降台目前的高度（公尺）
    posed: Vec<Vec<f32>>, // 機關移動後每面螢幕的三角形
    shape: stage::Shape,
    views: Vec<stage::View>,
    stage_path: Option<PathBuf>,
    editor: Option<editor::Editor>,
    kit: kit::Kit, // 自動設定用的模型和圖
    guides: Option<Vec<(u32, u32, Vec<u8>)>>, // 等著送進顯示卡的 output 圖
    export: Option<export::Export>, // 正在輸出 MP4
    out: (bool, usize, Option<(usize, usize)>, String), // 輸出視窗：開著、尺寸、範圍（None 整首）、上次結果
    shot: Option<export::Shot>, // 這次重畫要另外畫的一格
    canvas_aspect: f32,
    editing: bool, // 正在後台
    quit: bool, // 已提醒過有未儲存的修改
    pose_new: bool,
    lifts_saved: Vec<f32>,
    files: Vec<PathBuf>,
    songs: Vec<String>,
    song_id: String,
    song: Song,
    slot_of: Vec<Option<usize>>, // 螢幕 -> 播放槽
    player: Option<Player>,
    clear: Vec<usize>,
    check: Option<Arc<check::Progress>>,
    renderer: Arc<Mutex<Option<Result<Renderer, String>>>>,
    cam: Camera,
    flat: bool,
    labels: bool,
    message: String,
    meter: (f64, usize, f64), // 起始時間、已顯示格數、每秒格數
    load: [f64; 4], // 硬碟 MB/s、每格讀取/解壓/上傳毫秒
    cache: PathBuf,
    cache_size: u64,
    library: Vec<library::Entry>, // 已有順播檔的歌
    clear_used: Vec<Option<bool>>, // 每個播放槽的 Alpha 有沒有用到
    linked: usize, // 檢查中已接上幾支順播檔
    began: std::time::Instant,
    last_shown: Option<usize>,
    jumped: bool, // 剛按播放或跳到別處，聲音要重新對位
    speaker: Result<sound::Speaker, String>,
    volume: f32,
    listen: Option<usize>, // 聽哪一支（song.clips 的序號）
    music: Option<Arc<sound::Track>>,
    loading: Option<std::sync::mpsc::Receiver<Result<sound::Track, String>>>,
    music_error: String,
}

impl App {
    fn new(cc: &eframe::CreationContext, args: Vec<PathBuf>) -> App {
        fonts(&cc.egui_ctx);
        cc.egui_ctx.set_theme(egui::Theme::Dark);
        let (stage, stage_path, message) = default_stage();
        let shape = stage.shape();
        let views = stage.views(&shape);
        let mut a = App { stage, stage_new: true, lifts: vec![], posed: vec![], shape, stage_path, editor: None, export: None, out: Default::default(), shot: None, canvas_aspect: 16. / 9., kit: Default::default(), guides: None, editing: false, quit: false, cam: Camera::of(&views[0]), views, pose_new: true, lifts_saved: vec![], files: vec![], songs: vec![], song_id: String::new(), song: Song::default(), slot_of: vec![], player: None, clear: vec![], check: None, renderer: Default::default(), flat: false, labels: true, message, meter: (0., 0, 0.), load: Default::default(), cache: cache_dir(), cache_size: 0, library: vec![], clear_used: vec![], linked: 0, began: std::time::Instant::now(), last_shown: None, jumped: false, speaker: sound::Speaker::open(), volume: 0.8, listen: None, music: None, loading: None, music_error: String::new() };
        a.reset_lifts();
        a.cache_size = proxy::usage(&a.cache, false);
        a.library = library::load(&a.cache);
        a.song.assign = vec![None; a.stage.screens.len()];
        a.slot_of = vec![None; a.stage.screens.len()];
        if !args.is_empty() { a.open(&args, &cc.egui_ctx) }
        a
    }

    fn open(&mut self, paths: &[PathBuf], ctx: &egui::Context) {
        if let Some(j) = paths.iter().find(|p| p.extension().is_some_and(|e| e == "json")) {
            self.import_show(&j.clone(), ctx);
            return;
        }
        let files = movs(paths);
        let kit = kit::gather(paths);
        // 影片資料夾裡夾帶的縮圖或模型不算；直接拖模型、圖片，或資料夾裡沒有影片才算
        let direct = paths.iter().any(|p| !p.is_dir() && (auto::is_image(p) || kit::is_model(p) || manual::is_pdf(p)));
        if !kit.is_empty() && (direct || files.is_empty()) {
            self.editing = true;
            if let Some(p) = self.player.as_mut() { p.play(false) }
            let (model, rest): (Vec<PathBuf>, Vec<PathBuf>) = kit.into_iter().partition(|p| kit::is_model(p));
            let (papers, pics): (Vec<PathBuf>, Vec<PathBuf>) = rest.into_iter().partition(|p| manual::is_pdf(p));
            // 一次把模型和圖都丟進來，就直接開始；分次丟的，等按「開始」
            let go = !model.is_empty() && pics.len() > 1 && !self.editor.as_ref().is_some_and(|e| e.dirty);
            self.kit.add(model.into_iter().next(), pics, papers);
            if go { self.kit.start(ctx) }
            return;
        }
        if files.is_empty() { self.message = "找不到 .mov 或 .mp4 檔案".into(); return }
        self.message.clear();
        self.songs = files.iter().map(|f| song_of(f)).collect();
        self.songs.sort();
        self.songs.dedup();
        self.files = files;
        self.song_id = self.songs[0].clone();
        self.load_song(ctx);
    }

    fn load_song(&mut self, ctx: &egui::Context) {
        let files: Vec<PathBuf> = self.files.iter().filter(|f| song_of(f) == self.song_id).cloned().collect();
        self.song = Song::open(&self.stage, &files);
        // 每支都帶同一首音樂，預設從最小的檔案讀，載入最快
        let first = self.song.assign.iter().flatten().copied().filter(|&i| self.song.clips[i].audio.is_some()).min_by_key(|&i| self.song.clips[i].bytes());
        self.pick_music(first, ctx);
        self.rebuild(ctx);
    }

    fn pick_music(&mut self, i: Option<usize>, ctx: &egui::Context) {
        self.listen = i;
        self.music = None;
        self.music_error.clear();
        self.loading = None;
        if let Ok(s) = &self.speaker { s.set_track(None) }
        if let Some(c) = i.map(|i| self.song.clips[i].clone()) {
            let ((tx, rx), ctx) = (std::sync::mpsc::channel(), ctx.clone());
            std::thread::spawn(move || { let _ = tx.send(sound::load(&c)); ctx.request_repaint() });
            self.loading = Some(rx);
        }
    }

    fn rebuild(&mut self, ctx: &egui::Context) {
        if let Some(c) = self.check.take() { c.stop.store(true, Relaxed) }
        let at = self.player.as_ref().map_or(0, |p| p.target);
        self.player = None;
        self.clear = (0..self.stage.screens.len()).collect();
        let mut clips = vec![];
        self.slot_of = self.song.assign.iter().map(|a| a.map(|i| { clips.push(self.song.clips[i].clone()); clips.len() - 1 })).collect();
        if !clips.is_empty() {
            let c = ctx.clone();
            let mut p = Player::new(clips, self.stage.fps, threads(), Arc::new(move || c.request_repaint()));
            p.seek(at);
            self.player = Some(p);
        }
        self.last_shown = None;
        self.link();
    }

    /// 接上已經做好的順播檔
    fn link(&mut self) {
        if let Some(p) = self.player.as_mut() {
            for i in 0..p.slots.len() {
                if p.slots[i].proxy.is_none() { let x = proxy::load(&self.cache, &p.slots[i].clip); p.set_proxy(i, x.map(Arc::new)) }
            }
        }
        self.clear_used = self.player.iter().flat_map(|p| &p.slots).map(|s| s.proxy.as_ref().and_then(|p| check::used(&p.stats))).collect();
        if let Some(e) = self.entry() {
            if let Err(e) = library::put(&self.cache, e) { self.message = format!("無法記住這首歌：{e}") }
        }
        self.cache_size = proxy::usage(&self.cache, false);
        self.library = library::load(&self.cache);
    }

    /// 目前這首歌要記到清單的內容；沒有順播檔就不記
    fn entry(&self) -> Option<library::Entry> {
        let p = self.player.as_ref()?;
        let files: Vec<String> = p.slots.iter().filter_map(|s| Some(s.proxy.as_ref()?.path.file_name()?.to_string_lossy().into_owned())).collect();
        if files.is_empty() { return None }
        let paths: Vec<PathBuf> = p.slots.iter().filter_map(|s| std::path::absolute(&s.clip.path).ok()).collect();
        let mut dirs: Vec<PathBuf> = paths.iter().filter_map(|p| Some(p.parent()?.to_path_buf())).collect();
        dirs.sort();
        dirs.dedup();
        Some(library::Entry { id: self.song_id.clone(), title: library::title(&self.song_id, paths.first()?), show: self.stage.name.clone(), dirs, total: p.slots.len(), ready: files.len(), files, size: 0 })
    }

    fn library_ui(&mut self, ui: &mut egui::Ui) {
        let mine: Vec<usize> = (0..self.library.len()).filter(|&i| self.library[i].show.is_empty() || self.library[i].show == self.stage.name).collect();
        if mine.is_empty() { return }
        let busy = self.check.as_ref().is_some_and(|c| c.result.lock().unwrap().is_none());
        let now = self.entry().map(|e| (e.id, e.dirs));
        let (mut open, mut gone) = (None, None);
        egui::CollapsingHeader::new(RichText::new(format!("有順播檔的歌　{} 首", mine.len())).strong()).id_salt("library").default_open(true).show(ui, |ui| {
            if busy { ui.weak("檢查中，完成或停止後才能切換"); }
            ui.add_enabled_ui(!busy, |ui| egui::ScrollArea::vertical().id_salt("library").max_height(180.).show(ui, |ui| for (i, e) in mine.iter().map(|&i| (i, &self.library[i])) {
                ui.horizontal(|ui| {
                    let on = now.as_ref().is_some_and(|n| n.0 == e.id && n.1 == e.dirs);
                    let part = if e.ready < e.total { format!("　{}/{} 支", e.ready, e.total) } else { String::new() };
                    let place = e.dirs.iter().map(|d| d.display().to_string()).collect::<Vec<_>>().join("\n");
                    if ui.small_button("刪除").on_hover_text("只刪這首的順播檔，原始檔不會更動").clicked() { gone = Some(i) }
                    let text = format!("{}　{:.1} GB{part}", e.title, e.size as f64 / 1e9);
                    if ui.add(egui::Button::new(text).selected(on).truncate()).on_hover_text(place).clicked() && !on { open = Some(i) }
                });
            }));
        });
        if let Some(e) = open.map(|i| self.library[i].clone()) { self.open_entry(&e, ui.ctx()) }
        if let Some(e) = gone.map(|i| self.library[i].clone()) {
            let on = now.is_some_and(|n| n.0 == e.id && n.1 == e.dirs);
            if on { self.player = None } // 先關閉使用中的檔案
            if let Err(e) = library::remove(&self.cache, &e) { self.message = format!("無法刪除順播檔：{e}") }
            if on { self.rebuild(ui.ctx()) } else {
                self.cache_size = proxy::usage(&self.cache, false);
                self.library = library::load(&self.cache);
            }
        }
    }

    /// 重新讀原始檔的資料夾，才會用到最新輸出的版本
    fn open_entry(&mut self, e: &library::Entry, ctx: &egui::Context) {
        let files = movs(&e.dirs);
        if !files.iter().any(|f| song_of(f) == e.id) {
            self.message = format!("找不到「{}」的原始檔，請確認硬碟已接上：{}", e.title, e.dirs.iter().map(|d| d.display().to_string()).collect::<Vec<_>>().join("、"));
            return;
        }
        self.message.clear();
        self.songs = files.iter().map(|f| song_of(f)).collect();
        self.songs.sort();
        self.songs.dedup();
        self.files = files;
        self.song_id = e.id.clone();
        self.player = None; // 新的歌從頭開始
        self.load_song(ctx);
    }

    /// 讀回上次設定的高度
    fn reset_lifts(&mut self) {
        let all: LiftFile = std::fs::read_to_string(lift_note()).ok().and_then(|s| serde_json::from_str(&s).ok()).unwrap_or_default();
        let old = all.get(&self.stage.name);
        self.lifts = self.stage.lifts.iter().map(|l| old.and_then(|o| o.get(&l.name)).copied().filter(|h| h.is_finite()).unwrap_or(0.).clamp(l.min, l.max)).collect();
        self.lifts_saved = self.lifts.clone();
        self.pose_new = true;
    }

    fn lift_ui(&mut self, ui: &mut egui::Ui) {
        if self.stage.lifts.is_empty() { return }
        let old = self.lifts.clone();
        let mut keep = false;
        egui::CollapsingHeader::new(RichText::new("機關位置").strong()).id_salt("lifts").default_open(true).show(ui, |ui| {
            ui.horizontal_wrapped(|ui| {
                if ui.button("全部歸零").clicked() { self.lifts.fill(0.) }
                for p in &self.stage.presets {
                    if ui.button(&p.name).clicked() {
                        for (l, h) in self.stage.lifts.iter().zip(&mut self.lifts) { *h = p.values.get(&l.name).copied().unwrap_or(0.).clamp(l.min, l.max) }
                    }
                }
                keep = ui.button("＋ 存成陣型").on_hover_text("把現在的位置存成一個按鈕，可在後台改名或刪除").clicked();
            });
            ui.spacing_mut().slider_width = 170.;
            fn slider<'a>(h: &'a mut f32, l: &stage::Lift, name: &str) -> egui::Slider<'a> { egui::Slider::new(h, l.min..=l.max).step_by(if l.kind == stage::Move::Spin { 1. } else { 0.05 }).max_decimals(2).suffix(l.kind.unit()).text(name.to_string()) }
            let mut groups: Vec<&str> = vec![];
            for l in &self.stage.lifts { if !groups.contains(&l.group.as_str()) { groups.push(&l.group) } }
            for g in groups {
                let ids: Vec<usize> = (0..self.lifts.len()).filter(|&i| self.stage.lifts[i].group == g).collect();
                // 動法相同的整組一起調；各塊不同時顯示最高的
                let mut span = self.stage.lifts[ids[0]].clone();
                let same = ids.iter().all(|&i| self.stage.lifts[i].kind == span.kind);
                for &i in &ids { let l = &self.stage.lifts[i]; span.max = span.max.min(l.max); span.min = span.min.max(l.min) }
                if ids.len() > 1 && same {
                    let mut all = ids.iter().map(|&i| self.lifts[i]).fold(f32::MIN, f32::max).clamp(span.min, span.max);
                    if ui.add(slider(&mut all, &span, &format!("{g} 全部"))).changed() { for &i in &ids { self.lifts[i] = all } }
                    egui::CollapsingHeader::new(format!("{g} 單獨調整")).id_salt(("lift", g)).show(ui, |ui| {
                        for &i in &ids { let l = &self.stage.lifts[i]; ui.add(slider(&mut self.lifts[i], l, &l.name)); }
                    });
                } else {
                    for &i in &ids { let l = &self.stage.lifts[i]; ui.add(slider(&mut self.lifts[i], l, &l.name)); }
                }
            }
        });
        if keep {
            if self.editor.as_ref().is_some_and(|e| e.dirty) { self.message = "後台有未儲存的修改，請先儲存或放棄".into() } else {
                let mut s = self.stage.clone();
                s.presets.push(editor::preset(&s, &self.lifts));
                if self.save_show(&s) { self.stage = s; self.editor = None }
            }
        }
        if self.lifts != old { self.pose_new = true }
        // 放開滑鼠後才存檔
        if self.lifts_saved != self.lifts && !ui.input(|i| i.pointer.any_down()) {
            self.lifts_saved = self.lifts.clone();
            let mut m: LiftFile = std::fs::read_to_string(lift_note()).ok().and_then(|s| serde_json::from_str(&s).ok()).unwrap_or_default();
            m.insert(self.stage.name.clone(), self.stage.lifts.iter().map(|l| l.name.clone()).zip(self.lifts.iter().copied()).collect());
            let _ = std::fs::create_dir_all(proxy::default_dir());
            let _ = std::fs::write(lift_note(), serde_json::to_string(&m).unwrap_or_default());
        }
    }

    fn cache_ui(&mut self, ui: &mut egui::Ui) {
        let busy = self.check.as_ref().is_some_and(|c| c.result.lock().unwrap().is_none());
        egui::CollapsingHeader::new(format!("順播檔　{:.1} GB", self.cache_size as f64 / 1e9)).show(ui, |ui| {
            ui.weak("檢查時產生的小尺寸影片，只用於播放。原始檔不會更動。");
            ui.weak(self.cache.display().to_string());
            ui.add_enabled_ui(!busy, |ui| ui.horizontal(|ui| {
                if ui.button("換位置").on_hover_text("建議選空間足夠的 SSD").clicked() {
                    if let Some(d) = rfd::FileDialog::new().pick_folder() {
                        self.cache = d.join("hap-stage-cache");
                        let note = cache_note();
                        if let Some(d) = note.parent() { let _ = std::fs::create_dir_all(d); }
                        if let Err(e) = std::fs::write(note, self.cache.to_string_lossy().as_bytes()) { self.message = format!("無法記住位置：{e}") }
                        self.rebuild(ui.ctx());
                    }
                }
                if ui.button("全部刪除").clicked() {
                    self.player = None; // 先關閉使用中的檔案
                    proxy::usage(&self.cache, true);
                    self.rebuild(ui.ctx());
                }
            }));
        });
    }

    fn side(&mut self, ui: &mut egui::Ui) {
        let ctx = ui.ctx().clone();
        ui.horizontal_wrapped(|ui| {
            if ui.button(RichText::new("開啟影片資料夾").strong()).clicked() {
                if let Some(d) = rfd::FileDialog::new().pick_folder() { self.open(&[d], &ctx) }
            }
            if let Some(p) = editor::show_box(ui, &self.stage.name, self.stage_path.as_deref()) {
                if self.editor.as_ref().is_some_and(|e| e.dirty) { self.message = "後台有未儲存的修改，請先儲存或放棄".into() } else { self.open_show(&p, &ctx) }
            }
        });
        if !self.message.is_empty() { ui.colored_label(RED, &self.message); }
        self.library_ui(ui);
        if self.songs.len() > 1 {
            let mut pick = self.song_id.clone();
            let title = |s: &str| if s.is_empty() { "（沒有曲目編號）".to_string() } else { s.to_string() };
            ui.horizontal(|ui| {
                ui.label("曲目");
                egui::ComboBox::from_id_salt("song").selected_text(title(&pick)).show_ui(ui, |ui| {
                    for s in &self.songs { ui.selectable_value(&mut pick, s.clone(), title(s)); }
                });
            });
            if pick != self.song_id { self.song_id = pick; self.load_song(&ctx) }
        }
        for e in &self.song.errors { ui.colored_label(AMBER, e); }
        ui.separator();
        self.check_ui(ui);
        // 每完成一支就接上，不必等全部檢查完
        let done = self.check.as_ref().map_or(0, |c| c.clips.load(Relaxed));
        if done != self.linked { self.linked = done; if done > 0 { self.link() } }
        self.cache_ui(ui);
        ui.separator();
        self.lift_ui(ui);
        ui.separator();
        let have = self.song.assign.iter().flatten().count();
        ui.label(RichText::new(format!("螢幕　{have} / {} 有檔案", self.stage.screens.len())).strong());
        self.summary(ui);
        let mut changed = false;
        for k in 0..self.stage.screens.len() {
            let s = &self.stage.screens[k];
            let slot = self.slot_of[k];
            ui.horizontal(|ui| {
                match (slot, self.player.as_mut()) {
                    (Some(i), Some(p)) => {
                        let mut on = p.slots[i].visible;
                        if ui.checkbox(&mut on, &s.name).on_hover_text("取消勾選就不讀取這支，可減輕負擔").changed() { p.set_visible(i, on) }
                    }
                    _ => { ui.add_enabled(false, egui::Checkbox::new(&mut false, &s.name)); }
                }
                if !self.song.clips.is_empty() {
                    let name = |i: Option<usize>| i.map_or("無檔案".to_string(), |i| self.song.clips[i].path.file_name().unwrap_or_default().to_string_lossy().into_owned());
                    let mut pick = self.song.assign[k];
                    egui::ComboBox::from_id_salt(("clip", k)).width(ui.available_width() - 8.).truncate().selected_text(name(pick)).show_ui(ui, |ui| {
                        ui.selectable_value(&mut pick, None, name(None));
                        for i in 0..self.song.clips.len() { ui.selectable_value(&mut pick, Some(i), name(Some(i))); }
                    });
                    if pick != self.song.assign[k] { self.song.assign[k] = pick; changed = true }
                }
            });
            if let Some(i) = self.song.assign[k] {
                let c = &self.song.clips[i];
                ui.horizontal(|ui| {
                    ui.weak(format!("      {} 格　{}×{}　{}", c.total(), c.width, c.height, c.format()));
                    let used = slot.and_then(|i| self.clear_used.get(i).copied().flatten());
                    match (c.alpha, used) {
                        (false, _) => ui.weak("無 Alpha"),
                        (true, Some(false)) => ui.colored_label(AMBER, "有 Alpha（全不透明）").on_hover_text("格式帶 Alpha 通道，但整支沒有任何透明的地方"),
                        (true, Some(true)) => ui.colored_label(BLUE, "有 Alpha（有透明）"),
                        (true, None) => ui.colored_label(BLUE, "有 Alpha").on_hover_text("檢查整首後會知道實際有沒有透明的地方"),
                    };
                });
            }
            for w in self.song.warnings(&self.stage, k) { ui.colored_label(AMBER, format!("      {w}")); }
            if slot.is_some() && !self.stage.pieces.iter().any(|p| p.screen == k as i32) { ui.weak("      模型沒有這面，請切到「平面」檢視"); }
        }
        if changed { self.rebuild(&ctx) }
    }

    /// 載入後立即可知：各檔格數是否一致、時間軸上有沒有缺格
    fn summary(&self, ui: &mut egui::Ui) {
        let used: Vec<_> = self.song.assign.iter().flatten().map(|&i| &self.song.clips[i]).collect();
        if used.is_empty() { return }
        let mut len: Vec<usize> = used.iter().map(|c| c.total()).collect();
        len.sort();
        len.dedup();
        if len.len() == 1 { ui.colored_label(GREEN, format!("格數一致：全部都是 {} 格（{}）", len[0], timecode(len[0], self.stage.fps))); }
        else { ui.colored_label(RED, format!("格數不一致：最短 {} 格，最長 {} 格", len[0], len[len.len() - 1])); }
        let miss: usize = used.iter().map(|c| c.missing()).sum();
        if miss == 0 { ui.colored_label(GREEN, "檔案時間軸完整，沒有缺格"); }
        else { ui.colored_label(RED, format!("檔案共缺 {miss} 格")); }
    }

    fn check_ui(&mut self, ui: &mut egui::Ui) {
        let Some(p) = self.player.as_mut() else { ui.weak("把影片資料夾拖進視窗即可開始"); return };
        let mut jump = None;
        match &self.check {
            None => {
                let lack = p.slots.iter().filter(|s| s.proxy.is_none()).count();
                if lack > 0 { ui.colored_label(AMBER, format!("{lack} 支還沒有順播檔，直接播放原始檔可能會卡")); }
                if ui.button(RichText::new(if lack > 0 { "檢查整首＋產生順播檔" } else { "檢查整首" }).strong()).on_hover_text("逐格檢查缺格、黑畫面、重複格，同時產生播放用的小檔").clicked() {
                    self.began = std::time::Instant::now();
                    self.linked = 0;
                    p.play(false);
                    let c = ui.ctx().clone();
                    self.check = Some(check::start(p.slots.iter().map(|s| s.clip.clone()).collect(), Some(self.cache.clone()), threads(), move || c.request_repaint()));
                }
            }
            Some(c) => {
                let done = c.result.lock().unwrap();
                match done.as_ref() {
                    None => {
                        let (d, t) = (c.done.load(Relaxed), c.total.load(Relaxed).max(1));
                        ui.add(egui::ProgressBar::new(d as f32 / t as f32).text(format!("檢查中 {}%", (d as f64 * 100. / t as f64) as u32)));
                        let s = self.began.elapsed().as_secs_f64();
                        if s > 2. && d > 0 { let v = d as f64 / s; ui.weak(format!("{:.0} MB/s，還要約 {} 分鐘", v / 1e6, ((t - d.min(t)) as f64 / v / 60.).ceil())); }
                        if ui.button("停止").clicked() { c.stop.store(true, Relaxed); jump = Some(None) }
                    }
                    Some(list) => {
                        let note = c.note.lock().unwrap();
                        if !note.is_empty() { ui.colored_label(AMBER, note.as_str()); }
                        let bad = list.iter().filter(|i| i.error).count();
                        ui.horizontal(|ui| {
                            if list.is_empty() { ui.colored_label(GREEN, "檢查完成，沒有發現問題"); }
                            else { ui.label(RichText::new(format!("{bad} 個錯誤、{} 項需確認", list.len() - bad)).strong()); }
                            if ui.small_button("重新檢查").clicked() { jump = Some(None) }
                        });
                        egui::ScrollArea::vertical().id_salt("issues").max_height(260.).show(ui, |ui| for i in list {
                            let k = self.slot_of.iter().position(|s| *s == Some(i.clip)).unwrap_or(0);
                            let fps = p.slots[i.clip].clip.fps;
                            let span = if i.start == i.end { format!("#{}", i.start) } else { format!("#{}–{}", i.start, i.end) };
                            let text = format!("{}　{}　{}　{span}", self.stage.screens[k].name, i.kind, timecode(i.start, fps));
                            if ui.link(RichText::new(text).color(if i.error { RED } else { AMBER })).on_hover_text("跳到這一格").clicked() {
                                jump = Some(Some((i.start as f64 / fps * p.fps).round() as usize));
                            }
                            ui.weak(format!("　{}", i.note));
                        });
                    }
                }
            }
        }
        match jump {
            Some(None) => self.check = None,
            Some(Some(n)) => { p.play(false); p.seek(n) }
            None => {}
        }
    }

    fn transport(&mut self, ui: &mut egui::Ui) {
        let ctx = ui.ctx().clone();
        if self.player.is_some() { ui.horizontal(|ui| {
            ui.label("音樂");
            let name = |i: usize| self.song.clips[i].path.file_name().unwrap_or_default().to_string_lossy().into_owned();
            let mut pick = self.listen;
            egui::ComboBox::from_id_salt("music").width(320.).truncate().selected_text(pick.map_or("無".into(), name)).show_ui(ui, |ui| {
                ui.selectable_value(&mut pick, None, "無");
                for i in 0..self.song.clips.len() { if self.song.clips[i].audio.is_some() { ui.selectable_value(&mut pick, Some(i), name(i)); } }
            });
            ui.spacing_mut().slider_width = 110.;
            if ui.add(egui::Slider::new(&mut self.volume, 0.0..=1.0).show_value(false).text("音量")).changed() {
                if let Ok(s) = &self.speaker { s.set_volume(self.volume) }
            }
            if self.loading.is_some() { ui.spinner(); ui.weak("載入聲音"); }
            if let Err(e) = &self.speaker { ui.colored_label(AMBER, e); }
            if !self.music_error.is_empty() { ui.colored_label(AMBER, &self.music_error); }
            if pick != self.listen { self.pick_music(pick, &ctx) }
        }); }
        let Some(p) = self.player.as_mut() else { return };
        if p.playing {
            let [mb, r, d, u] = self.load;
            let small = p.slots.iter().filter(|s| s.visible && s.proxy.is_some()).count();
            let all = p.slots.iter().filter(|s| s.visible).count();
            ui.weak(format!("順播檔 {small}/{all}　硬碟 {mb:.0} MB/s（全速需要 {:.0}）　平均每支每格：讀取 {r:.1} ms、解壓 {d:.1} ms　上傳顯示卡 {u:.1} ms", p.need() / 1e6));
        }
        ui.horizontal(|ui| {
            if ui.button(if p.playing { "暫停" } else { "播放" }).clicked() { let on = !p.playing; p.play(on) }
            for (t, d) in [("上一格", -1isize), ("下一格", 1)] {
                if ui.button(t).clicked() { p.play(false); p.seek(p.target.saturating_add_signed(d)) }
            }
            let n = p.shown.unwrap_or(0);
            ui.monospace(format!("{}  #{n}", timecode(n, p.fps)));
            if ui.button("輸出 MP4…").on_hover_text("用目前的視角，連同聲音輸出成一支影片").clicked() { p.play(false); self.out.0 = true }
            let mut half = p.stride == 2;
            if ui.checkbox(&mut half, "每 2 格播 1 格").on_hover_text("電腦跑不動時使用").changed() { p.stride = if half { 2 } else { 1 } }
            if p.playing && self.meter.2 > 0. {
                let v = self.meter.2;
                ui.colored_label(if v < 0.95 * p.fps / p.stride as f64 { AMBER } else { GREEN }, format!("{v:.0} fps"));
            }
            if p.skipped > 0 { ui.colored_label(AMBER, format!("播放掉 {} 格", p.skipped)).on_hover_text("這台電腦播放時來不及顯示的格數，不是影片檔的問題"); }
            let mut t = p.target;
            ui.spacing_mut().slider_width = (ui.available_width() - 16.).max(80.);
            if ui.add(egui::Slider::new(&mut t, 0..=p.total.max(1) - 1).show_value(false)).changed() { p.seek(t) }
        });
    }

    fn keys(&mut self, ctx: &egui::Context) {
        if self.editing { return }
        if ctx.memory(|m| m.focused().is_some()) { ctx.memory_mut(|m| if let Some(f) = m.focused() { m.surrender_focus(f) }) }
        let Some(p) = self.player.as_mut() else { return };
        ctx.input(|i| {
            if i.key_pressed(Key::Space) { let on = !p.playing; p.play(on) }
            let k = if i.modifiers.shift { 10 } else { 1 };
            for (key, d) in [(Key::ArrowLeft, -k), (Key::ArrowRight, k)] {
                if i.key_pressed(key) { p.play(false); p.seek(p.target.saturating_add_signed(d)) }
            }
            if i.key_pressed(Key::Home) { p.seek(0) }
        });
    }

    fn canvas(&mut self, ui: &mut egui::Ui, uploads: Vec<(usize, Arc<player::Picture>)>) {
        let (rect, r) = ui.allocate_exact_size(ui.available_size(), egui::Sense::click_and_drag());
        self.edit_click(&r, rect);
        let d = r.drag_delta();
        if r.dragged_by(egui::PointerButton::Primary) {
            self.cam.yaw -= d.x * 0.3;
            self.cam.pitch = (self.cam.pitch + d.y * 0.3).clamp(-5., 89.);
        } else if r.dragged() {
            let ((a, b, _), k) = (self.cam.axes(), self.cam.dist * 0.728 / rect.height().max(1.));
            self.cam.at = view::mad(view::mad(self.cam.at, a, -d.x * k), b, d.y * k);
        }
        if r.hovered() {
            let z = ui.input(|i| i.smooth_scroll_delta.y);
            self.cam.dist = (self.cam.dist * (-z * 0.002).exp()).clamp(0.5, 3000.);
        }
        let aspect = rect.width() / rect.height().max(1.);
        self.canvas_aspect = aspect;
        let (tiles, size) = view::flat_layout(&self.stage.screens);
        let flat = self.flat && !self.editing;
        let vp = if flat { view::flat_matrix(size, aspect) } else { self.cam.matrix(aspect) };
        let state = |k: usize| self.slot_of[k].and_then(|i| self.player.as_ref().map(|p| (&p.slots[i], p.slots[i].state)));
        let items = (0..self.stage.screens.len()).map(|k| match state(k) {
            Some((s, st)) => Item { on: s.visible && st != "已結束", alert: s.visible && !st.is_empty() },
            None => Item { on: false, alert: false },
        }).collect();
        let screen_of = |slot: usize| self.slot_of.iter().position(|s| *s == Some(slot));
        let scene = Mutex::new(Scene { vp, flat, edit: self.editor.as_ref().filter(|_| self.editing).map(|e| e.items()), items, uploads: uploads.into_iter().filter_map(|(i, p)| Some((screen_of(i)?, p))).collect(), clear: std::mem::take(&mut self.clear), guides: self.guides.take(), shot: self.shot.take() });
        let rend = self.renderer.clone();
        let stage = std::mem::take(&mut self.stage_new).then(|| self.stage.screens.clone());
        let pose = (std::mem::take(&mut self.pose_new) || stage.is_some()).then(|| {
            let (v, body) = self.stage.pose(&self.shape, &self.lifts);
            let p = self.stage.merge(&v, body);
            self.posed = p.0.clone();
            p
        });
        let edit = self.editor.as_mut().filter(|e| self.editing && e.touch).map(|e| {
            e.touch = false;
            e.shape = e.draft.shape();
            e.views = e.draft.views(&e.shape);
            e.posed = e.draft.pose(&e.shape, &e.test).0;
            e.posed.clone()
        });
        if let Some(e) = self.editor.as_mut().filter(|e| self.editing && e.aim.is_some()) {
            let sel = e.aim.take() == Some(true);
            (self.cam.at, self.cam.dist) = e.target(sel);
            ui.ctx().request_repaint();
        }
        ui.painter().add(egui::PaintCallback { rect, callback: Arc::new(egui_glow::CallbackFn::new(move |_, painter| {
            let gl = painter.gl();
            let mut g = rend.lock().unwrap();
            let slot = g.get_or_insert_with(|| Renderer::new(gl));
            if let Ok(r) = slot {
                if let Some(s) = &stage { r.set_stage(gl, s) }
                if let Some(p) = &pose { r.set_pose(gl, &p.0, &p.1) }
                if let Some(p) = &edit { r.set_edit(gl, p) }
                let mut s = scene.lock().unwrap();
                r.paint(gl, &s);
                s.uploads.clear();
                s.guides = None;
                s.shot = None;
            }
        })) });
        match self.renderer.lock().unwrap().as_ref() {
            Some(Err(e)) | Some(Ok(Renderer { error: Some(e), .. })) => { ui.painter().text(rect.center(), Align2::CENTER_CENTER, e, FontId::proportional(18.), RED); }
            _ => {}
        }
        if self.editing { return }
        if self.player.is_none() {
            ui.painter().text(rect.center_top() + egui::vec2(0., 40.), Align2::CENTER_TOP, "把這首歌的影片資料夾拖到這裡", FontId::proportional(24.), Color32::WHITE);
        }
        for (k, s) in self.stage.screens.iter().enumerate() {
            let st = state(k).map_or("", |s| if s.0.visible { s.1 } else { "" });
            if !self.labels && st.is_empty() { continue }
            let p = if flat { let t = tiles[k]; Some([t[0], t[1], 0.]) } else { self.posed.get(k).and_then(|v| anchor(v)) };
            let Some((x, y)) = p.and_then(|p| view::project(&vp, p)) else { continue };
            let pos = rect.min + egui::vec2(x * rect.width(), y * rect.height());
            if !rect.contains(pos) { continue }
            let text = if st.is_empty() { s.name.clone() } else { format!("{}　{st}", s.name) };
            let g = ui.painter().layout_no_wrap(text, FontId::proportional(13.), Color32::WHITE);
            let at = if flat { pos + egui::vec2(4., 4.) } else { pos - g.size() / 2. };
            let bg = if st.is_empty() { Color32::from_black_alpha(170) } else { Color32::from_rgb(196, 0, 24) };
            ui.painter().rect_filled(egui::Rect::from_min_size(at, g.size()).expand2(egui::vec2(5., 2.)), 3., bg);
            ui.painter().galley(at, g, Color32::WHITE);
        }
    }
}

/// 標籤位置：第一塊三角形中心附近，環狀分布的立屏才不會全部疊在正中央
fn anchor(v: &[f32]) -> Option<[f32; 3]> {
    if v.is_empty() { return None }
    let n = (v.len() / 5) as f32;
    let c = [0, 1, 2].map(|k| v.iter().skip(k).step_by(5).sum::<f32>() / n);
    let near = v.chunks(5).map(|q| { let d = view::sub([q[0], q[1], q[2]], c); view::dot(d, d) }).fold(f32::MAX, f32::min).sqrt();
    let at = |q: &[f32]| [q[0], q[1], q[2]];
    let up = v.chunks_exact(15).map(|t| view::norm(view::cross(view::sub(at(&t[5..]), at(t)), view::sub(at(&t[10..]), at(t))))[1].abs()).sum::<f32>() / n * 3.;
    // 環狀分布的立屏中心是空的，改取最靠近觀眾（z 最大）的頂點
    if up > 0.3 || near < 1. || v.len() <= 60 { return Some(c) }
    v.chunks(5).max_by(|a, b| a[2].total_cmp(&b[2])).map(at)
}

impl App {
    /// 後台：點 3D 畫面選零件
    fn edit_click(&mut self, r: &egui::Response, rect: egui::Rect) {
        let Some(e) = self.editor.as_mut().filter(|_| self.editing && r.clicked()) else { return };
        let Some(p) = r.interact_pointer_pos() else { return };
        let (x, y) = ((p.x - rect.min.x) / rect.width(), (p.y - rect.min.y) / rect.height().max(1.));
        let (eye, dir) = self.cam.ray(x, y, rect.width() / rect.height().max(1.));
        e.click(eye, dir, r.ctx.input(|i| i.modifiers.shift || i.modifiers.command));
        r.ctx.request_repaint();
    }
}

impl eframe::App for App {
    fn update(&mut self, ctx: &egui::Context, _: &mut eframe::Frame) {
        let drop: Vec<PathBuf> = ctx.input(|i| i.raw.dropped_files.iter().filter_map(|f| f.path.clone()).collect());
        if !drop.is_empty() && self.export.is_none() { self.open(&drop, ctx) }
        self.kit_poll(ctx);
        if self.export.is_none() { self.keys(ctx) }
        egui::SidePanel::right("side").default_width(360.).show(ctx, |ui| egui::ScrollArea::vertical().show(ui, |ui| if self.export.is_some() { ui.disable(); self.side(ui) } else if self.editing { self.editor_ui(ui) } else { self.side(ui) }));
        egui::TopBottomPanel::bottom("bar").show(ctx, |ui| { ui.add_space(6.); if self.export.is_some() { self.export_ui(ui) } else { self.transport(ui) } ui.add_space(4.) });
        egui::TopBottomPanel::top("top").show(ctx, |ui| ui.horizontal(|ui| {
            if self.export.is_some() { ui.disable() }
            for (t, f, e) in [("舞台", false, false), ("平面", true, false), ("後台", false, true)] {
                let on = self.editing == e && (e || self.flat == f);
                let dirty = e && self.editor.as_ref().is_some_and(|e| e.dirty);
                if ui.selectable_label(on, if dirty { "後台（未儲存）" } else { t }).clicked() {
                    self.editing = e;
                    if !e { self.flat = f }
                    if e { if let Some(p) = self.player.as_mut() { p.play(false) } }
                    if let Some(e) = &mut self.editor { e.touch = true }
                }
            }
            ui.separator();
            // 後台顯示修改中的視角
            let draft = self.editor.as_ref().filter(|e| self.editing && !e.views.is_empty()).map(|e| if e.draft.views.is_empty() { &e.views } else { &e.draft.views });
            for v in draft.unwrap_or(&self.views) { if ui.button(&v.name).clicked() { self.cam = Camera::of(v); self.flat = false } }
            ui.separator();
            ui.checkbox(&mut self.labels, "名稱");
            ui.weak("左鍵拖：旋轉　右鍵拖：平移　滾輪：縮放　空白鍵：播放　←→：逐格");
        }));
        if ctx.input(|i| i.viewport().close_requested()) && !self.quit && self.editor.as_ref().is_some_and(|e| e.dirty) {
            ctx.send_viewport_cmd(egui::ViewportCommand::CancelClose);
            self.quit = true;
            self.editing = true;
            self.message = "後台有未儲存的修改。要放棄的話，再關閉一次即可".into();
        }
        let dt = ctx.input(|i| i.unstable_dt).min(0.25) as f64;
        let now = ctx.input(|i| i.time);
        let mut up = vec![];
        self.export_window(ctx);
        if self.export.is_some() { up = self.export_step(ctx) } else if let Some(p) = self.player.as_mut() {
            self.jumped |= std::mem::take(&mut p.moved);
            if let Some(r) = self.loading.as_ref().and_then(|r| r.try_recv().ok()) {
                self.loading = None;
                match r {
                    Ok(t) => { let t = Arc::new(t); if let Ok(s) = &self.speaker { s.set_track(Some(t.clone())); s.seek(p.clock()) } self.music = Some(t) }
                    Err(e) => self.music_error = e,
                }
            }
            let voice = self.speaker.as_ref().ok().filter(|_| self.music.is_some());
            // 使用者拖曳或逐格後（時間差大），先把聲音移到同一位置
            if let Some(s) = voice { if !p.playing || self.jumped { s.seek(p.clock()); s.run(p.playing && !p.preroll) } }
            let was = p.clock();
            up = p.tick(dt, voice.and_then(|s| if p.playing && !self.jumped { s.position() } else { None }));
            self.jumped = false;
            if let Some(s) = voice {
                s.run(p.playing && !p.preroll);
                if p.clock() < was - 0.5 { s.seek(p.clock()) } // 播完從頭循環
            }
            if p.playing {
                if let (Some(a), Some(b)) = (self.last_shown, p.shown) { if b != a { self.meter.1 += 1 } }
                if now - self.meter.0 > 1. {
                    self.meter = (now, 0, if self.meter.0 > 0. { self.meter.1 as f64 / (now - self.meter.0) } else { 0. });
                    let l = [&p.load.bytes, &p.load.read_us, &p.load.decode_us, &p.load.jobs].map(|x| x.swap(0, Relaxed) as f64);
                    let up = self.renderer.lock().unwrap().as_ref().and_then(|r| r.as_ref().ok()).map_or(0., |r| r.upload_ms as f64);
                    self.load = [l[0] / 1e6, l[1] / l[3].max(1.) / 1000., l[2] / l[3].max(1.) / 1000., up];
                }
                ctx.request_repaint();
            } else { self.meter = (now, 0, 0.) }
            if p.settling() { ctx.request_repaint_after(std::time::Duration::from_millis(50)) }
            self.last_shown = p.shown;
        }
        egui::CentralPanel::default().frame(egui::Frame::NONE).show(ctx, |ui| self.canvas(ui, up));
    }
}

fn fonts(ctx: &egui::Context) {
    let list = ["C:/Windows/Fonts/msjh.ttc", "C:/Windows/Fonts/msyh.ttc", "C:/Windows/Fonts/mingliu.ttc", "/System/Library/Fonts/PingFang.ttc", "/System/Library/Fonts/STHeiti Medium.ttc", "/System/Library/Fonts/Hiragino Sans GB.ttc", "/usr/share/fonts/opentype/noto/NotoSansCJK-Regular.ttc"];
    if let Some(b) = list.iter().find_map(|p| std::fs::read(p).ok()) {
        let mut f = egui::FontDefinitions::default();
        f.font_data.insert("cjk".into(), Arc::new(egui::FontData::from_owned(b)));
        for v in f.families.values_mut() { v.push("cjk".into()) }
        ctx.set_fonts(f);
    }
}

/// 場次 -> 機關 -> 位置
type LiftFile = std::collections::BTreeMap<String, std::collections::BTreeMap<String, f32>>;
fn lift_note() -> PathBuf { proxy::default_dir().join("lifts.json") }

fn cache_note() -> PathBuf { proxy::default_dir().join("location.txt") }

/// HAP_STAGE_CACHE > 使用者選過的位置 > 預設
fn cache_dir() -> PathBuf {
    std::env::var_os("HAP_STAGE_CACHE").map(PathBuf::from).or_else(|| std::fs::read_to_string(cache_note()).ok().map(PathBuf::from)).unwrap_or_else(proxy::default_dir)
}

fn default_stage() -> (Stage, Option<PathBuf>, String) {
    let empty = Stage { name: "新場次".into(), fps: 30., ..Default::default() };
    let Some(p) = editor::last_show() else { return (empty, None, "還沒有舞台。按上方「後台」建立場次，或把 stage.json 放在程式旁邊".into()) };
    match Stage::load(&p) { Ok(s) => (s, Some(p), String::new()), Err(e) => (empty, None, e) }
}

/// 命令列模式：--check 列出問題；--bench 測讀取與解壓速度（不開視窗）
fn headless(mode: &str, paths: &[PathBuf]) -> i32 {
    let (stage, _, e) = default_stage();
    if !e.is_empty() { eprintln!("{e}") }
    let song = Song::open(&stage, &movs(paths));
    for e in &song.errors { println!("! {e}") }
    let mut ids = vec![];
    for k in 0..stage.screens.len() {
        if let Some(i) = song.assign[k] {
            println!("{} <- {} {}", stage.screens[k].id, Path::new(song.clips[i].path.file_name().unwrap()).display(), song.warnings(&stage, k).join("；"));
            ids.push((k, song.clips[i].clone()));
        }
    }
    let clips: Vec<_> = ids.iter().map(|x| x.1.clone()).collect();
    if clips.is_empty() { return 1 }
    let t = std::time::Instant::now();
    if mode == "--bench" {
        let mut p = Player::new(clips, stage.fps, threads(), Arc::new(|| {}));
        for i in 0..p.slots.len() { let x = proxy::load(&cache_dir(), &p.slots[i].clip); p.set_proxy(i, x.map(Arc::new)) }
        println!("順播檔 {}/{}", p.slots.iter().filter(|s| s.proxy.is_some()).count(), p.slots.len());
        p.playing = true;
        let (mut n, mut bytes) = (0, 0);
        let mut last = std::time::Instant::now();
        while t.elapsed().as_secs_f64() < 8. {
            let up = p.tick((last.elapsed().as_secs_f64() * 100.).min(0.25), None); // 時鐘調快，量極限
            last = std::time::Instant::now();
            if up.is_empty() { std::thread::sleep(std::time::Duration::from_micros(200)); continue }
            n += 1;
            bytes += up.iter().flat_map(|u| u.1.planes.iter()).map(|p| p.1.len()).sum::<usize>();
        }
        let s = t.elapsed().as_secs_f64();
        println!("{:.1} fps（需要 {}），{:.2} GB/s", n as f64 / s, stage.fps, bytes as f64 / s / 1e9);
        return 0;
    }
    let c = check::start(clips.clone(), Some(cache_dir()), threads(), || {});
    while c.result.lock().unwrap().is_none() { std::thread::sleep(std::time::Duration::from_millis(20)) }
    let g = c.result.lock().unwrap();
    for i in g.as_ref().unwrap() {
        println!("[{}] {} {} {}-{} {} {}", if i.error { "錯誤" } else { "需確認" }, stage.screens[ids[i.clip].0].id, i.kind, i.start, i.end, timecode(i.start, clips[i.clip].fps), i.note);
    }
    let note = c.note.lock().unwrap();
    if !note.is_empty() { println!("! {note}") }
    println!("{:.1} 秒", t.elapsed().as_secs_f64());
    g.as_ref().unwrap().iter().any(|i| i.error) as i32
}

/// --auto 輸出.json 模型與圖片…：不開視窗跑一次自動設定
fn auto_cli(args: &[PathBuf]) -> i32 {
    let go = || -> hap::Res<()> {
        let (out, files) = args.split_first().ok_or("用法：--auto 輸出.json 模型 圖片…")?;
        let mut pieces = vec![];
        for m in files.iter().filter(|f| kit::is_model(f)) { pieces.extend(stage::import(m)?) }
        let book = kit::papers(&files.iter().filter(|f| manual::is_pdf(f)).cloned().collect::<Vec<_>>(), &mut |e| eprintln!("{e}"));
        let images: Vec<PathBuf> = files.iter().filter(|f| auto::is_image(f)).cloned().collect();
        let name = out.file_stem().unwrap_or_default().to_string_lossy();
        let mut r = auto::run(&name, 30., pieces, &images, &book, &|s| eprintln!("{s}"))?;
        for f in &r.found { println!("{}　{}　{:?} {}", r.stage.screens[f.screen].name, r.stage.pieces.iter().filter(|p| p.screen == f.screen as i32).count(), f.sure, f.text) }
        println!("{}", r.note);
        if r.stage.lifts.is_empty() { println!("可分成 {} 座機關", auto::lifts(&mut r.stage)) } else { println!("{} 座機關", r.stage.lifts.len()) }
        r.stage.save(out)
    };
    match go() { Ok(()) => 0, Err(e) => { eprintln!("{e}"); 1 } }
}

fn main() -> eframe::Result {
    let mut args: Vec<PathBuf> = std::env::args_os().skip(1).map(PathBuf::from).collect();
    if let Some(m) = args.first().and_then(|a| a.to_str()).filter(|a| *a == "--check" || *a == "--bench").map(String::from) {
        std::process::exit(headless(&m, &args.split_off(1)));
    }
    if args.first().is_some_and(|a| a == "--read") {
        for p in &args[1..] {
            println!("== {}", p.display());
            if p.extension().is_some_and(|e| e == "pdf") { println!("{:#?}", manual::load(p)); continue }
            let t = std::time::Instant::now();
            for t in ai::reader().unwrap().read(&image::open(p).unwrap().to_rgb8(), 960.).unwrap() { println!("{:.2} {:?} {:?}", t.sure, t.text, t.at.map(|x| x as i32)) }
            println!("{:?}", t.elapsed());
        }
        return Ok(());
    }
    if args.first().is_some_and(|a| a == "--auto") { std::process::exit(auto_cli(&args.split_off(1))) }
    // 顯示卡不支援反鋸齒時，關掉反鋸齒重開一次
    let plain = std::env::var_os("HAP_STAGE_PLAIN").is_some();
    let opts = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default().with_inner_size([1500., 880.]).with_title("演唱會預覽通用").with_drag_and_drop(true),
        depth_buffer: 24,
        multisampling: if plain { 0 } else { 4 },
        renderer: eframe::Renderer::Glow,
        ..Default::default()
    };
    let r = eframe::run_native("hap-stage", opts, Box::new(move |cc| Ok(Box::new(App::new(cc, args)))));
    match r {
        Err(eframe::Error::NoGlutinConfigs(..)) if !plain => {
            if let Ok(exe) = std::env::current_exe() {
                let _ = std::process::Command::new(exe).args(std::env::args_os().skip(1)).env("HAP_STAGE_PLAIN", "1").status();
            }
            Ok(())
        }
        Err(e) => {
            rfd::MessageDialog::new().set_level(rfd::MessageLevel::Error).set_title("演唱會預覽通用").set_description(format!("無法開啟視窗，請更新顯示卡驅動程式。\n{e}")).show();
            Err(e)
        }
        Ok(()) => Ok(()),
    }
}

/// 輸出 MP4
impl App {
    fn export_window(&mut self, ctx: &egui::Context) {
        let (mut open, mut go) = (self.out.0, false);
        let Some(p) = self.player.as_ref().filter(|_| open && self.export.is_none()) else { return };
        let (total, now, fps) = (p.total, p.target, p.fps);
        // 沒有順播檔的 MP4、高畫質 DXV 畫不出來；其他格式只是比較慢
        let blank = p.slots.iter().filter(|s| s.visible && s.proxy.is_none() && s.clip.external()).count();
        let slow = p.slots.iter().filter(|s| s.visible && s.proxy.is_none()).count();
        egui::Window::new("輸出 MP4").open(&mut open).collapsible(false).resizable(false).anchor(Align2::CENTER_CENTER, [0., 0.]).show(ctx, |ui| {
            ui.label("用現在的視角、螢幕開關和機關高度輸出。先轉好角度再按開始。");
            ui.horizontal(|ui| { ui.label("尺寸"); for (i, s) in export::SIZES.iter().enumerate() { ui.selectable_value(&mut self.out.1, i, s.0); } });
            ui.horizontal(|ui| {
                ui.label("範圍");
                let mut part = self.out.2.is_some();
                ui.selectable_value(&mut part, false, "整首");
                ui.selectable_value(&mut part, true, "只要一段");
                if part != self.out.2.is_some() { self.out.2 = part.then_some((0, total)) }
            });
            if let Some((a, b)) = &mut self.out.2 {
                *b = (*b).min(total);
                *a = (*a).min(b.saturating_sub(1));
                ui.horizontal(|ui| {
                    if ui.button("起點設為目前位置").clicked() { *a = now; if *b <= now { *b = total } }
                    if ui.button("終點設為目前位置").clicked() { *b = now + 1; if *a >= *b { *a = 0 } }
                });
                ui.monospace(format!("{} ～ {}", timecode(*a, fps), timecode(*b - 1, fps)));
            }
            ui.label(match self.listen.filter(|_| self.music.is_some() || self.loading.is_some()) { Some(i) => format!("聲音　{}", self.song.clips[i].path.file_name().unwrap_or_default().to_string_lossy()), None => "聲音　無（下方「音樂」可以選）".into() });
            if blank > 0 { ui.colored_label(AMBER, format!("有 {blank} 支影片還沒有順播檔，輸出時會是黑的。請先按「檢查整首＋產生順播檔」")); }
            else if slow > 0 { ui.weak("還沒有順播檔的影片會直接讀原始檔，輸出會比較久。"); }
            if !self.out.3.is_empty() { ui.colored_label(BLUE, &self.out.3); }
            if self.loading.is_some() { ui.weak("聲音載入中，載入完就能開始"); }
            go = ui.add_enabled(self.loading.is_none(), egui::Button::new(RichText::new("開始輸出").strong())).clicked();
        });
        self.out.0 = open;
        if !go { return }
        let view = if self.flat { "平面" } else { "舞台" };
        let name: String = format!("{}_{view}.mp4", self.song_id).chars().map(|c| if "\\/:*?\"<>|".contains(c) { '_' } else { c }).collect();
        // HAP_STAGE_EXPORT：自動測試用，不開存檔視窗
        let Some(path) = std::env::var_os("HAP_STAGE_EXPORT").map(PathBuf::from).or_else(|| rfd::FileDialog::new().add_filter("MP4", &["mp4"]).set_file_name(name).save_file()) else { return };
        let path = if path.extension().is_some_and(|e| e.eq_ignore_ascii_case("mp4")) { path } else { PathBuf::from(format!("{}.mp4", path.display())) };
        let (_, w, h) = export::SIZES[self.out.1];
        let aspect = w as f32 / h as f32;
        let mut vp = if self.flat { view::flat_matrix(view::flat_layout(&self.stage.screens).1, aspect) } else { self.cam.matrix(aspect) };
        // 視窗比 16:9 寬時縮小一點，視窗裡看得到的都會在影片裡
        let k = (aspect / self.canvas_aspect).min(1.);
        if !self.flat { for c in 0..4 { vp[c * 4] *= k; vp[c * 4 + 1] *= k } }
        let range = self.out.2.unwrap_or((0, total));
        self.export = Some(export::Export::start(path, (w, h), vp, range, fps, self.music.clone()));
        let p = self.player.as_mut().unwrap();
        p.play(false);
        p.exporting = true;
        p.refresh();
        if let Ok(s) = &self.speaker { s.run(false) }
    }

    /// 每次重畫推進一格
    fn export_step(&mut self, ctx: &egui::Context) -> Vec<(usize, Arc<player::Picture>)> {
        let (Some(x), Some(p)) = (self.export.as_mut(), self.player.as_mut()) else { return vec![] };
        ctx.request_repaint();
        if let Some(r) = x.result() {
            self.out.3 = match r { Ok(()) => format!("已存成 {}", x.path.display()), Err(e) => e };
            self.out.0 = true;
            p.exporting = false;
            p.seek(x.from);
            self.export = None;
            return vec![];
        }
        let taken = x.taken.load(Relaxed) + x.from;
        if x.asked {
            // 視窗縮到最小時不會重畫，那一格要重來
            if taken > x.next { x.next = taken } else { p.refresh() }
            x.asked = false;
        }
        if x.next >= x.to { x.close(); return vec![] }
        if x.busy() { ctx.request_repaint_after(std::time::Duration::from_millis(4)); return vec![] }
        p.target = x.next;
        let up = p.tick(0., None);
        if p.shown == Some(x.next) { self.shot = x.shot(); x.asked = self.shot.is_some() }
        up
    }

    fn export_ui(&mut self, ui: &mut egui::Ui) {
        let Some(x) = self.export.as_mut() else { return };
        let (k, t) = (x.progress(), x.began.elapsed().as_secs_f32());
        ui.horizontal(|ui| {
            if ui.button("取消輸出").clicked() { x.cancel() }
            let left = if k > 0.02 { format!("　還要約 {}", clock((t / k * (1. - k)) as u64)) } else { String::new() };
            ui.add(egui::ProgressBar::new(k).text(format!("輸出 MP4　{} / {} 格{left}", x.next - x.from, x.to - x.from)));
        });
    }
}

fn clock(s: u64) -> String { if s < 60 { format!("{s} 秒") } else { format!("{} 分 {} 秒", s / 60, s % 60) } }
