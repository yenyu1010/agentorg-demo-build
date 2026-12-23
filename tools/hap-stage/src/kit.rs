//! 後台的「自動設定」：收集模型、input 圖、output 圖，丟到背景比對，完成後開成新場次。
use crate::auto::{self, Outcome, Sure};
use crate::manual::{self, Manual};
use crate::{editor, stage, App, AMBER, BLUE, GREEN, RED};
use eframe::egui::{self, RichText};
use std::path::{Path, PathBuf};
use std::sync::mpsc::{channel, Receiver};

enum Msg { Step(String), Done(Result<Outcome, String>) }

#[derive(Default)]
pub struct Kit {
    pub model: Option<PathBuf>,
    pub images: Vec<PathBuf>,
    pub papers: Vec<PathBuf>, // PDF 說明書
    job: Option<Receiver<Msg>>,
    step: String,
    error: String,
}

pub fn is_model(p: &Path) -> bool { p.extension().is_some_and(|e| ["fbx", "obj"].iter().any(|x| e.eq_ignore_ascii_case(x))) }

/// 拖進來的模型與圖片，資料夾往下找三層
pub fn gather(paths: &[PathBuf]) -> Vec<PathBuf> {
    fn walk(p: &Path, deep: u8, out: &mut Vec<PathBuf>) {
        if p.is_dir() {
            if deep > 0 { for e in std::fs::read_dir(p).into_iter().flatten().flatten() { walk(&e.path(), deep - 1, out) } }
        } else if (auto::is_image(p) || is_model(p) || manual::is_pdf(p)) && !p.file_name().unwrap_or_default().to_string_lossy().starts_with("._") { out.push(p.into()) }
    }
    let mut v = vec![];
    for p in paths { walk(p, 3, &mut v) }
    v.sort();
    v
}

/// 讀說明書；讀不到只提醒，不影響其他步驟
pub fn papers(list: &[PathBuf], warn: &mut dyn FnMut(String)) -> Manual {
    let mut m = Manual::default();
    for p in list {
        match manual::load(p) {
            Ok(n) => { m.entries.extend(n.entries); m.sizes.extend(n.sizes); m.fps = m.fps.or(n.fps) }
            Err(e) => warn(e),
        }
    }
    m
}

impl Kit {
    pub fn add(&mut self, model: Option<PathBuf>, pics: Vec<PathBuf>, papers: Vec<PathBuf>) {
        if self.job.is_some() { return }
        if model.is_some() { self.model = model }
        for p in pics { if !self.images.contains(&p) { self.images.push(p) } }
        for p in papers { if !self.papers.contains(&p) { self.papers.push(p) } }
        self.error.clear();
    }

    pub fn start(&mut self, ctx: &egui::Context) {
        if self.job.is_some() { return }
        let (tx, rx) = channel();
        let (model, images, pdf, ctx) = (self.model.clone(), self.images.clone(), self.papers.clone(), ctx.clone());
        self.job = Some(rx);
        self.error.clear();
        self.step = "讀取中".into();
        std::thread::spawn(move || {
            let say = |s: String| { let _ = tx.send(Msg::Step(s)); ctx.request_repaint() };
            let work = || -> Result<Outcome, String> {
                let pieces = match &model { Some(m) => { say("讀取模型".into()); stage::import(m)? } None => vec![] };
                let mut warn = vec![];
                if !pdf.is_empty() { say("讀說明書".into()) }
                let book = papers(&pdf, &mut |e| warn.push(e));
                let mut o = auto::run("新場次", 30., pieces, &images, &book, &say)?;
                for w in warn { o.note += &format!("。{w}") }
                Ok(o)
            };
            // 壞掉的檔案不能讓畫面永遠停在「比對中」
            let r = std::panic::catch_unwind(std::panic::AssertUnwindSafe(work)).unwrap_or_else(|_| Err("自動設定失敗，請改用手動設定".into()));
            let _ = tx.send(Msg::Done(r));
            ctx.request_repaint();
        });
    }
}

impl App {
    pub fn kit_poll(&mut self, ctx: &egui::Context) {
        while let Some(m) = self.kit.job.as_ref().and_then(|j| j.try_recv().ok()) {
            match m {
                Msg::Step(s) => self.kit.step = s,
                Msg::Done(Err(e)) => { self.kit.job = None; self.kit.error = e }
                Msg::Done(Ok(o)) => {
                    let Some(path) = self.new_show(o.stage, ctx) else { self.kit.job = None; return };
                    self.kit = Kit::default();
                    let mut e = editor::Editor::new(&self.stage);
                    e.found = o.found.into_iter().map(|f| (self.stage.screens[f.screen].id.clone(), (f.screen, f.sure, f.text))).collect();
                    // 樂器、喇叭會擋住屏，先藏起來
                    e.hidden = self.stage.pieces.iter().enumerate().filter(|(_, p)| p.name.starts_with("其他零件")).map(|x| x.0).collect();
                    e.guide = true;
                    e.aim = Some(false);
                    e.note = format!("{}。已存成「{}」", o.note, path.file_stem().unwrap_or_default().to_string_lossy());
                    self.guides = Some(o.guides);
                    self.editor = Some(e);
                    self.editing = true;
                }
            }
        }
    }

    pub fn kit_ui(&mut self, ui: &mut egui::Ui) {
        let dirty = self.editor.as_ref().is_some_and(|e| e.dirty);
        let k = &mut self.kit;
        let empty = k.model.is_none() && k.images.is_empty() && k.papers.is_empty();
        let (mut alone, mut start) = (false, false);
        ui.group(|ui| {
            ui.set_width(ui.available_width());
            ui.label(RichText::new("自動設定新場次").strong());
            if k.job.is_some() {
                ui.horizontal(|ui| { ui.spinner(); ui.label(&k.step); });
                return;
            }
            ui.weak("把舞台模型、input 圖、全部 output 圖一起拖進視窗，會自動建好螢幕並對好位置。有 PDF 說明書也一起丟。");
            if !empty {
                let name = |p: &PathBuf| p.file_name().unwrap_or_default().to_string_lossy().into_owned();
                match &k.model { Some(m) => ui.colored_label(GREEN, format!("模型　{}", name(m))), None => ui.colored_label(AMBER, "模型　還沒有（FBX 或 OBJ）") };
                match k.images.len() { 0 => ui.colored_label(AMBER, "圖片　還沒有（input 1 張、全部 output）"), n => ui.colored_label(GREEN, format!("圖片　{n} 張（最大的，或檔名有 input 的，會當成 input）")).on_hover_text(k.images.iter().map(name).collect::<Vec<_>>().join("\n")) };
                if k.papers.is_empty() { ui.weak("說明書　沒有也可以（PDF）"); } else { ui.colored_label(GREEN, format!("說明書　{}", k.papers.iter().map(name).collect::<Vec<_>>().join("、"))); }
            }
            if !k.error.is_empty() { ui.colored_label(RED, &k.error); }
            ui.horizontal_wrapped(|ui| {
                if ui.button("選檔案…").clicked() {
                    let mut all: Vec<&str> = vec!["fbx", "obj", "pdf", "FBX", "OBJ", "PDF"];
                    all.extend(auto::IMAGES);
                    if let Some(f) = rfd::FileDialog::new().add_filter("模型、圖片、說明書", &all).pick_files() {
                        k.add(f.iter().find(|p| is_model(p)).cloned(), f.iter().filter(|p| auto::is_image(p)).cloned().collect(), f.into_iter().filter(|p| manual::is_pdf(p)).collect());
                    }
                }
                start = ui.add_enabled(!k.images.is_empty(), egui::Button::new(RichText::new("開始").strong())).clicked();
                if k.model.is_some() && k.images.is_empty() { alone = ui.button("只把模型匯入目前場次").on_hover_text("不用圖片，自己手動設定螢幕").clicked() }
                if !empty && ui.button("清除").clicked() { *k = Kit::default() }
            });
            if dirty && !k.images.is_empty() { ui.colored_label(AMBER, "目前場次有未儲存的修改，按「開始」會放棄那些修改"); }
            if !k.images.is_empty() && k.model.is_none() { ui.colored_label(BLUE, "沒有模型也可以開始，會先照 input 排成平面"); }
        });
        if start { let c = ui.ctx().clone(); self.kit.start(&c) }
        if alone { if let Some(m) = self.kit.model.take() { self.editor.get_or_insert_with(|| editor::Editor::new(&self.stage)).add_model(&m) } }
    }
}

pub fn colour(s: Sure) -> egui::Color32 { match s { Sure::Yes => GREEN, Sure::Check => AMBER, Sure::No => RED } }

/// 兩面螢幕的位置對調（外形相同、認錯的時候用）
pub fn swap(s: &mut stage::Stage, a: usize, b: usize) {
    for p in &mut s.pieces { if p.screen == a as i32 { p.screen = b as i32 } else if p.screen == b as i32 { p.screen = a as i32 } }
}
