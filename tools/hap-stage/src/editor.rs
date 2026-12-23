//! 後台：建立與修改場次（舞台模型、螢幕、機關、陣型、視角）。
use crate::stage::{import, pixels, Lift, Move, Piece, Preset, Screen, Shape, Stage};
use crate::view::{self, EditItem, V3};
use crate::{proxy, App, AMBER, BLUE, GREEN, RED};
use eframe::egui::{self, DragValue, RichText};
use crate::auto::Sure;
use std::collections::{BTreeSet, HashMap};
use std::path::{Path, PathBuf};

pub fn shows_dir() -> PathBuf { proxy::default_dir().with_file_name("hap-stage-shows") }
fn current_note() -> PathBuf { shows_dir().join("current.txt") }
pub fn builtin() -> Option<PathBuf> { std::env::current_exe().ok()?.parent().map(|d| d.join("stage.json")).filter(|p| p.exists()) }

/// 上次用的場次；沒有就用程式旁的舞台檔
pub fn last_show() -> Option<PathBuf> {
    std::fs::read_to_string(current_note()).ok().map(PathBuf::from).filter(|p| p.is_file()).or_else(builtin)
}
pub fn remember(p: &Path) {
    let _ = std::fs::create_dir_all(shows_dir());
    let _ = std::fs::write(current_note(), p.to_string_lossy().as_bytes());
}

/// 可選的場次：(顯示名稱, 檔案)
pub fn shows() -> Vec<(String, PathBuf)> {
    let mut v: Vec<(String, PathBuf)> = std::fs::read_dir(shows_dir()).into_iter().flatten().flatten().map(|e| e.path())
        .filter(|p| p.extension().is_some_and(|e| e == "json")).map(|p| (p.file_stem().unwrap_or_default().to_string_lossy().into_owned(), p)).collect();
    v.sort();
    if let Some(p) = builtin() { v.insert(0, ("內建舞台".into(), p)) }
    v
}

/// 不會蓋掉別的場次的檔名；`keep` 是自己目前的檔案
fn file_for(name: &str, keep: Option<&Path>) -> PathBuf {
    let s: String = name.trim().chars().map(|c| if c.is_control() || "\\/:*?\"<>|.".contains(c) { '_' } else { c }).collect();
    let s = if s.is_empty() { "未命名".to_string() } else { s };
    (1..).map(|i| shows_dir().join(if i == 1 { format!("{s}.json") } else { format!("{s} {i}.json") })).find(|p| !p.exists() || keep == Some(p.as_path())).unwrap()
}

#[derive(PartialEq, Clone, Copy)]
enum Tab { Screens, Lifts, Looks }

pub struct Editor {
    pub draft: Stage,
    pub shape: Shape,
    pub touch: bool,  // 形狀要重算
    pub dirty: bool,  // 有未儲存的修改
    pub test: Vec<f32>, // 試動機關
    pub posed: Vec<Vec<f32>>,
    pub views: Vec<crate::stage::View>, // 依目前修改算出的視角
    sel: BTreeSet<usize>,
    pub hidden: BTreeSet<usize>, // 暫時不看的零件
    pub aim: Option<bool>, // 鏡頭要對準：true 選取的，false 全部
    tab: Tab,
    screen: Option<usize>,
    lift: Option<usize>,
    unused: bool, // 顯示未使用的零件
    filter: String,
    scale: f32,
    pub note: String,
    pub found: HashMap<String, (usize, Sure, String)>, // 自動設定的結果：螢幕代號 ->（output 圖序號、把握、說明）
    pub guide: bool, // 3D 上顯示 output 圖
    sure: bool, // 刪除場次的第二次確認
}

impl Editor {
    pub fn new(s: &Stage) -> Editor {
        Editor { test: vec![0.; s.lifts.len()], draft: s.clone(), shape: Shape::default(), touch: true, dirty: false, posed: vec![], views: vec![], sel: BTreeSet::new(), hidden: BTreeSet::new(), found: HashMap::new(), guide: false, aim: None, tab: Tab::Screens, screen: None, lift: None, unused: true, filter: String::new(), scale: 1., note: String::new(), sure: false }
    }

    fn edited(&mut self) { self.touch = true; self.dirty = true }

    fn visible(&self, i: usize) -> bool { !self.hidden.contains(&i) && (self.draft.pieces[i].screen >= 0 || self.unused || self.draft.pieces[i].show) }

    /// 鏡頭要對準的範圍
    pub fn target(&self, sel: bool) -> (V3, f32) {
        let v: Vec<f32> = (0..self.posed.len()).filter(|&i| if sel { self.sel.contains(&i) } else { self.visible(i) }).flat_map(|i| self.posed[i].iter().copied()).collect();
        crate::stage::around(&v)
    }

    /// 刪掉零件，並讓選取和隱藏的編號跟著對上
    fn drop_pieces(&mut self, gone: impl Fn(usize) -> bool) {
        let mut i = 0;
        self.draft.pieces.retain(|_| { i += 1; !gone(i - 1) });
        self.sel.clear();
        self.hidden.clear();
        self.edited();
    }

    pub fn items(&self) -> Vec<EditItem> {
        (0..self.draft.pieces.len()).map(|i| {
            let p = &self.draft.pieces[i];
            let mark = self.sel.contains(&i) || match self.tab {
                Tab::Screens => self.screen.is_some_and(|k| p.screen == k as i32),
                Tab::Lifts => self.lift.is_some_and(|k| p.lift == k as i32),
                Tab::Looks => false,
            };
            let guide = self.draft.screens.get(p.screen as usize).filter(|_| self.guide && p.screen >= 0).and_then(|s| self.found.get(&s.id)).map(|f| f.0);
            EditItem { on: self.visible(i), screen: p.screen, selected: self.sel.contains(&i), mark, guide }
        }).collect()
    }

    /// 點 3D 畫面選零件；加按 Shift 或 Ctrl 可多選
    pub fn click(&mut self, eye: V3, dir: V3, many: bool) {
        let hit = view::pick(&self.posed, eye, dir, |i| self.visible(i));
        if !many { self.sel.clear() }
        let Some(i) = hit else { return };
        if !self.sel.remove(&i) { self.sel.insert(i); }
        let p = &self.draft.pieces[i];
        if self.tab == Tab::Screens && p.screen >= 0 { self.screen = Some(p.screen as usize) }
        if self.tab == Tab::Lifts && p.lift >= 0 { self.lift = Some(p.lift as usize) }
    }

    pub fn add_model(&mut self, path: &Path) {
        let new = match import(path) { Ok(v) => v, Err(e) => { self.note = e; return } };
        let (n, at) = (new.len(), self.draft.pieces.len());
        self.draft.pieces.extend(new);
        let mut made = 0;
        for i in at..at + n {
            // 名稱含像素尺寸的，直接建成螢幕
            let name = self.draft.pieces[i].name.clone();
            if let Some((w, h)) = pixels(&name) { let k = self.add_screen(&name, w, h); self.draft.pieces[i].screen = k as i32; made += 1 }
        }
        self.note = format!("匯入 {n} 個零件，其中 {made} 個名稱帶有像素尺寸，已自動建成螢幕");
        let tri: usize = self.draft.pieces.iter().map(|p| p.vertices.len() / 15).sum();
        if tri > 400_000 { self.note += &format!("。模型有 {} 萬個面，操作可能會慢，建議刪掉用不到的零件", tri / 10_000) }
        self.aim = Some(false);
        self.edited();
    }

    fn add_screen(&mut self, name: &str, width: u32, height: u32) -> usize {
        // 檔名裡通常沒有尺寸，關鍵字去掉它
        let short = name.to_lowercase().replace(&format!("{width}x{height}"), "");
        let short = short.trim_matches(|c: char| !c.is_alphanumeric()).to_string();
        let alias = if short.is_empty() { name.to_lowercase() } else { short };
        self.draft.screens.push(Screen { id: name.into(), name: name.into(), width, height, aliases: vec![alias], ..Default::default() });
        self.draft.screens.len() - 1
    }
}

/// 有改動才標記
macro_rules! edit { ($e:expr, $r:expr) => { if $r.changed() { $e.touch = true; $e.dirty = true } } }

impl App {
    pub fn open_show(&mut self, path: &Path, ctx: &egui::Context) {
        match Stage::load(path) {
            Ok(s) => {
                self.editor = None;
                self.stage_path = Some(path.into());
                self.message.clear();
                remember(path);
                self.use_stage(s, ctx);
                self.cam = view::Camera::of(&self.views[0]);
            }
            Err(e) => self.message = e,
        }
    }

    pub fn use_stage(&mut self, s: Stage, ctx: &egui::Context) {
        self.stage = s;
        self.stage_new = true;
        self.shape = self.stage.shape();
        self.views = self.stage.views(&self.shape);
        self.reset_lifts();
        self.load_song(ctx);
    }

    /// 存檔；內建舞台會另存成自己的場次
    pub fn save_show(&mut self, s: &Stage) -> bool {
        let old = self.stage_path.clone().filter(|p| p.starts_with(shows_dir()));
        let path = file_for(&s.name, old.as_deref());
        if let Err(e) = s.save(&path) { self.message = e; return false }
        if let Some(o) = old.filter(|o| *o != path) { let _ = std::fs::remove_file(o); }
        remember(&path);
        self.stage_path = Some(path);
        true
    }

    /// 匯入別人給的舞台檔：複製一份成為自己的場次
    pub fn import_show(&mut self, from: &Path, ctx: &egui::Context) {
        match Stage::load(from) {
            Ok(s) => {
                let path = file_for(&s.name, None);
                match s.save(&path) { Ok(()) => self.open_show(&path, ctx), Err(e) => self.message = e }
            }
            Err(e) => self.message = e,
        }
    }

    /// 存成新的場次並打開
    pub fn new_show(&mut self, mut s: Stage, ctx: &egui::Context) -> Option<PathBuf> {
        let p = file_for(&s.name, None);
        s.name = p.file_stem().unwrap().to_string_lossy().into_owned();
        if let Err(e) = s.save(&p) { self.message = e; return None }
        self.open_show(&p, ctx);
        Some(p)
    }

    fn show_row(&mut self, ui: &mut egui::Ui) {
        let ctx = ui.ctx().clone();
        let dirty = self.editor.as_ref().is_some_and(|e| e.dirty);
        let own = self.stage_path.clone().filter(|p| p.starts_with(shows_dir()));
        ui.horizontal(|ui| {
            ui.label("場次");
            ui.add_enabled_ui(!dirty, |ui| if let Some(p) = show_box(ui, &self.stage.name, self.stage_path.as_deref()) { self.open_show(&p, &ctx) });
        });
        ui.add_enabled_ui(!dirty, |ui| ui.horizontal_wrapped(|ui| {
            if ui.button("新增").on_hover_text("建立空白場次，再匯入 3D 模型或手動加螢幕").clicked() {
                let s = Stage { name: "新場次".into(), fps: 30., ..Default::default() };
                self.new_show(s, &ctx);
            }
            if ui.button("複製").on_hover_text("以目前場次為底，另建一個").clicked() {
                let mut s = self.stage.clone();
                s.name = format!("{} 複本", s.name);
                self.new_show(s, &ctx);
            }
            if ui.button("匯入").on_hover_text("讀取別台電腦匯出的舞台檔").clicked() {
                if let Some(f) = rfd::FileDialog::new().add_filter("舞台檔", &["json"]).pick_file() { self.import_show(&f, &ctx) }
            }
            if ui.button("匯出").on_hover_text("存成一個檔案，可給別台電腦匯入").clicked() {
                if let Some(f) = rfd::FileDialog::new().add_filter("舞台檔", &["json"]).set_file_name(format!("{}.json", self.stage.name)).save_file() {
                    if let Err(e) = self.stage.save(&f) { self.message = e }
                }
            }
            if let Some(p) = own {
                let sure = self.editor.as_ref().is_some_and(|e| e.sure);
                if ui.button(if sure { RichText::new("確定刪除？").color(RED) } else { "刪除".into() }).clicked() {
                    if sure {
                        if let Err(e) = std::fs::remove_file(&p) { self.message = format!("無法刪除：{e}") }
                        else if let Some((_, p)) = shows().into_iter().next() { self.open_show(&p, &ctx) }
                        else { self.editor = None; self.stage_path = None; self.use_stage(Stage { name: "新場次".into(), fps: 30., ..Default::default() }, &ctx) }
                    } else if let Some(e) = &mut self.editor { e.sure = true }
                }
            }
        }));
        if dirty { ui.weak("有未儲存的修改，儲存或放棄後才能換場次"); }
    }

    pub fn editor_ui(&mut self, ui: &mut egui::Ui) {
        self.show_row(ui);
        self.kit_ui(ui);
        if self.editor.is_none() { self.editor = Some(Editor::new(&self.stage)) }
        if !self.message.is_empty() { ui.colored_label(RED, &self.message); }
        let cam = self.cam;
        let e = self.editor.as_mut().unwrap();
        let (mut save, mut drop_all) = (false, false);
        ui.separator();
        ui.horizontal(|ui| {
            ui.label("名稱");
            if ui.add(egui::TextEdit::singleline(&mut e.draft.name).desired_width(190.)).changed() { e.dirty = true }
            ui.label("fps");
            if ui.add(DragValue::new(&mut e.draft.fps).range(1.0..=120.0).speed(0.1)).changed() { e.dirty = true }
        });
        ui.horizontal(|ui| {
            save = ui.add_enabled(e.dirty, egui::Button::new(RichText::new("儲存並套用").strong())).clicked();
            drop_all = ui.add_enabled(e.dirty, egui::Button::new("放棄修改")).clicked();
            if e.dirty { ui.colored_label(AMBER, "未儲存"); } else { ui.colored_label(GREEN, "已儲存"); }
        });
        ui.separator();
        ui.horizontal(|ui| {
            for (t, n) in [(Tab::Screens, "1 螢幕"), (Tab::Lifts, "2 機關"), (Tab::Looks, "3 陣型與視角")] { ui.selectable_value(&mut e.tab, t, n); }
        });
        if !e.note.is_empty() { ui.colored_label(BLUE, &e.note); }
        match e.tab { Tab::Screens => screens(ui, e), Tab::Lifts => lifts(ui, e), Tab::Looks => looks(ui, e, cam) }
        ui.separator();
        pieces(ui, e);
        if drop_all { self.editor = None }
        if save {
            let s = self.editor.as_ref().unwrap().draft.clone();
            let old = self.stage.name.clone();
            if self.save_show(&s) {
                if old != s.name { let _ = crate::library::rename(&self.cache, &old, &s.name); }
                self.use_stage(s, &ui.ctx().clone());
                self.message.clear();
                if let Some(e) = &mut self.editor { e.dirty = false }
            }
        }
    }
}

/// 場次選單；選了別的就回傳檔案
pub fn show_box(ui: &mut egui::Ui, now: &str, path: Option<&Path>) -> Option<PathBuf> {
    let mut pick = None;
    egui::ComboBox::from_id_salt("show").width(230.).truncate().selected_text(now).show_ui(ui, |ui| {
        for (n, p) in shows() { if ui.selectable_label(path == Some(p.as_path()), n).clicked() { pick = Some(p) } }
    });
    pick.filter(|p| path != Some(p.as_path()))
}

fn names(p: &Piece, s: &Stage) -> String {
    let a = s.screens.get(p.screen as usize).map(|s| s.name.as_str());
    let b = s.lifts.get(p.lift as usize).map(|l| l.name.as_str());
    match (a, b) { (Some(a), Some(b)) => format!("　→ {a}・{b}"), (Some(a), _) | (_, Some(a)) => format!("　→ {a}"), _ => String::new() }
}

fn screens(ui: &mut egui::Ui, e: &mut Editor) {
    let n = e.sel.len();
    ui.horizontal_wrapped(|ui| {
        if ui.button("匯入 3D 模型…").on_hover_text("FBX 或 OBJ，也可以直接拖進視窗。物件名稱帶有像素尺寸（例如 main_1920x1080）會自動建成螢幕").clicked() {
            if let Some(f) = rfd::FileDialog::new().add_filter("3D 模型", &["fbx", "obj", "FBX", "OBJ"]).pick_file() { e.add_model(&f) }
        }
        if ui.button("加長方形螢幕").on_hover_text("沒有模型時，直接輸入尺寸和位置").clicked() {
            let k = e.add_screen(&format!("螢幕 {}", e.draft.screens.len() + 1), 1920, 1080);
            let name = e.draft.screens[k].name.clone();
            e.draft.pieces.push(Piece { screen: k as i32, ..Piece::rectangle(name, 9.6, 5.4) });
            e.screen = Some(k);
            e.edited();
        }
        if ui.add_enabled(n > 0, egui::Button::new(format!("用選取的 {n} 個零件建螢幕"))).clicked() {
            let first = e.draft.pieces[*e.sel.first().unwrap()].name.clone();
            let (w, h) = pixels(&first).unwrap_or((1920, 1080));
            let k = e.add_screen(&first, w, h);
            e.draft.screens[k].planar = n > 1;
            for &i in &e.sel { e.draft.pieces[i].screen = k as i32 }
            e.screen = Some(k);
            e.edited();
        }
    });
    if e.draft.screens.is_empty() { ui.weak("還沒有螢幕。先匯入 3D 模型，或加長方形螢幕。"); return }
    if !e.found.is_empty() {
        ui.checkbox(&mut e.guide, "在舞台上顯示 output 圖").on_hover_text("字看起來是正的、位置也對，就是對好了");
        ui.horizontal(|ui| for (s, t) in [(Sure::Yes, "對好了"), (Sure::Check, "請確認"), (Sure::No, "要手動指定")] { ui.colored_label(crate::kit::colour(s), format!("■ {t}")); });
    }
    egui::ScrollArea::vertical().id_salt("screens").max_height(170.).auto_shrink([false, true]).show(ui, |ui| for (k, s) in e.draft.screens.iter().enumerate() {
        let c = e.draft.pieces.iter().filter(|p| p.screen == k as i32).count();
        let mut text = RichText::new(format!("{}　{}×{}　{c} 個零件", s.name, s.width, s.height));
        if let Some(f) = e.found.get(&s.id) { text = text.color(crate::kit::colour(f.1)) }
        if ui.selectable_label(e.screen == Some(k), text).clicked() { e.screen = Some(k); e.sel.clear() }
    });
    let Some(k) = e.screen.filter(|&k| k < e.draft.screens.len()) else { ui.weak("點清單或 3D 畫面選一面螢幕來修改"); return };
    ui.group(|ui| {
        let id = e.draft.screens[k].id.clone();
        if let Some(f) = e.found.get_mut(&id).filter(|f| f.1 != Sure::Yes) {
            ui.horizontal_wrapped(|ui| {
                ui.colored_label(crate::kit::colour(f.1), &f.2);
                if ui.button("我確認過了").clicked() { f.1 = Sure::Yes }
            });
            if f.1 == Sure::No { ui.weak("在 3D 畫面點選它的零件（Shift 可多選），再按下面的「加進來」"); }
        }
        let s = &mut e.draft.screens[k];
        ui.horizontal(|ui| {
            ui.label("名稱");
            edit!(e, ui.add(egui::TextEdit::singleline(&mut s.name).desired_width(110.)));
            ui.label("像素");
            edit!(e, ui.add(DragValue::new(&mut s.width).range(1..=32768)));
            ui.label("×");
            edit!(e, ui.add(DragValue::new(&mut s.height).range(1..=32768)));
        });
        ui.horizontal(|ui| {
            ui.label("檔名關鍵字").on_hover_text("檔名含有其中一個就對到這面螢幕，用逗號分開");
            let id = ui.id().with(("alias", k));
            let mut t = ui.data(|d| d.get_temp::<String>(id)).unwrap_or_else(|| s.aliases.join(", "));
            let r = ui.add(egui::TextEdit::singleline(&mut t).desired_width(ui.available_width()));
            if r.changed() {
                s.aliases = t.split([',', '，', '、']).map(|x| x.trim().to_lowercase()).filter(|x| !x.is_empty()).collect();
                e.dirty = true;
            }
            if r.has_focus() { ui.data_mut(|d| d.insert_temp(id, t)) } else { ui.data_mut(|d| d.remove::<String>(id)) }
        });
        let s = &mut e.draft.screens[k];
        ui.horizontal(|ui| {
            ui.label("貼圖");
            edit!(e, ui.selectable_value(&mut s.planar, false, "用模型座標"));
            edit!(e, ui.selectable_value(&mut s.planar, true, "正面攤平").on_hover_text("畫面方向不對時，看 3D 上的箭頭和「上」字再調整"));
        });
        ui.horizontal_wrapped(|ui| {
            if ui.button("轉 90°").clicked() { s.turn = (s.turn + 1) % 4; e.touch = true; e.dirty = true }
            edit!(e, ui.toggle_value(&mut s.mirror, "左右鏡像"));
            edit!(e, ui.toggle_value(&mut s.flip, "上下顛倒"));
            edit!(e, ui.toggle_value(&mut s.back, "換到背面").on_hover_text("整面變成深色時，表示畫面在另一面"));
        });
        let mine: Vec<usize> = (0..e.draft.pieces.len()).filter(|&i| e.draft.pieces[i].screen == k as i32).collect();
        egui::CollapsingHeader::new(format!("這面螢幕的零件　{} 個", mine.len())).id_salt("mine").default_open(mine.len() < 6).show(ui, |ui| {
            ui.weak("一支影片分成好幾塊時，填每塊在影片中的位置");
            egui::ScrollArea::vertical().id_salt("mine").max_height(220.).show(ui, |ui| for i in mine { piece(ui, e, i, k) });
        });
        ui.horizontal(|ui| {
            let more = e.sel.iter().filter(|&&i| e.draft.pieces[i].screen != k as i32).count();
            if ui.add_enabled(more > 0, egui::Button::new(format!("把選取的 {more} 個零件加進來"))).clicked() {
                for &i in &e.sel { e.draft.pieces[i].screen = k as i32 }
                e.edited();
            }
            let mut to = None;
            egui::ComboBox::from_id_salt("swap").width(90.).selected_text("和別面對調").show_ui(ui, |ui| for (j, s) in e.draft.screens.iter().enumerate().filter(|x| x.0 != k) {
                if ui.selectable_label(false, &s.name).clicked() { to = Some(j) }
            });
            if let Some(j) = to { crate::kit::swap(&mut e.draft, k, j); e.edited() }
            if ui.button("刪除這面螢幕").clicked() { e.draft.drop_screen(k); e.screen = None; e.sel.clear(); e.hidden.clear(); e.edited() }
        });
    });
}

/// 螢幕裡的一個零件：在影片中的位置、手動長方形的尺寸與擺放
fn piece(ui: &mut egui::Ui, e: &mut Editor, i: usize, k: usize) {
    let (w, h) = (e.draft.screens[k].width, e.draft.screens[k].height);
    let p = &mut e.draft.pieces[i];
    ui.horizontal(|ui| {
        if p.size.is_none() && ui.small_button("移出").clicked() { p.screen = -1; p.rect = None; e.touch = true; e.dirty = true }
        ui.label(&p.name);
        let mut part = p.rect.is_some();
        if ui.checkbox(&mut part, "只用影片的一部分").changed() { p.rect = part.then_some([0, 0, w, h]); e.touch = true; e.dirty = true }
    });
    if let Some(r) = &mut p.rect {
        ui.horizontal(|ui| for (n, v, max) in r.iter_mut().zip(["左", "上", "寬", "高"]).zip([w, h, w, h]).map(|((v, n), m)| (n, v, m)) {
            ui.label(n);
            edit!(e, ui.add(DragValue::new(v).range(0..=max)));
        });
    }
    if let Some(s) = &mut p.size {
        ui.horizontal(|ui| for (n, v) in ["寬", "高"].into_iter().zip(s) {
            ui.label(n);
            edit!(e, ui.add(DragValue::new(v).range(0.05..=200.).speed(0.05).suffix(" m")));
        });
    }
    ui.horizontal(|ui| for (n, v) in ["左右", "高低", "前後"].into_iter().zip(&mut p.at) {
        ui.label(n);
        edit!(e, ui.add(DragValue::new(v).speed(0.05).max_decimals(2).suffix(" m")));
    });
    ui.horizontal(|ui| for (n, v) in [("轉向", &mut p.yaw), ("仰角", &mut p.pitch)] {
        ui.label(n);
        edit!(e, ui.add(DragValue::new(v).range(-180.0..=180.).speed(0.5).max_decimals(1).suffix("°")));
    });
    ui.separator();
}

fn lifts(ui: &mut egui::Ui, e: &mut Editor) {
    let n = e.sel.len();
    if ui.add_enabled(n > 0, egui::Button::new(format!("用選取的 {n} 個零件建機關"))).on_disabled_hover_text("先在 3D 畫面點選會一起動的零件，按住 Shift 可多選").clicked() {
        let name = format!("機關 {}", e.draft.lifts.len() + 1);
        e.draft.lifts.push(Lift { group: "機關".into(), name, min: 0., max: 2., kind: Move::Up, body: true });
        e.test.push(0.);
        let k = e.draft.lifts.len() - 1;
        for &i in &e.sel { e.draft.pieces[i].lift = k as i32 }
        e.lift = Some(k);
        e.edited();
    }
    if ui.button("依台面自動分機關").on_hover_text("每塊水平的台面各建一座，貼著它的立面會跟著一起動。不需要的再刪掉").clicked() {
        let n = crate::auto::lifts(&mut e.draft);
        e.test.resize(e.draft.lifts.len(), 0.);
        e.note = if n > 0 { format!("建了 {n} 座機關，請檢查上下限") } else { "沒有找到可以分的台面".into() };
        e.sel.clear();
        e.hidden.clear();
        e.edited();
    }
    if e.draft.lifts.is_empty() { ui.weak("還沒有機關。先在 3D 畫面點選會一起動的零件（按住 Shift 可多選），再按上面的按鈕。地屏和它的立面屏要選在一起。"); return }
    egui::ScrollArea::vertical().id_salt("lifts").max_height(200.).auto_shrink([false, true]).show(ui, |ui| for (k, l) in e.draft.lifts.iter().enumerate() {
        let c = e.draft.pieces.iter().filter(|p| p.lift == k as i32).count();
        let what = Move::ALL.iter().find(|m| m.0 == l.kind).unwrap().1;
        if ui.selectable_label(e.lift == Some(k), format!("{}　{what} {}～{}{}　{c} 個零件", l.name, l.min, l.max, l.kind.unit())).clicked() { e.lift = Some(k); e.sel.clear() }
    });
    let Some(k) = e.lift.filter(|&k| k < e.draft.lifts.len()) else { ui.weak("點清單選一座機關來修改"); return };
    ui.group(|ui| {
        let l = &mut e.draft.lifts[k];
        ui.horizontal(|ui| {
            ui.label("名稱");
            let old = l.name.clone();
            if ui.add(egui::TextEdit::singleline(&mut l.name).desired_width(100.)).changed() {
                // 陣型以名稱記錄，一起改
                for p in &mut e.draft.presets { if let Some(v) = p.values.remove(&old) { p.values.insert(l.name.clone(), v); } }
                e.dirty = true;
            }
            ui.label("群組").on_hover_text("同群組可以用一條拉桿一起調");
            edit!(e, ui.add(egui::TextEdit::singleline(&mut l.group).desired_width(80.)));
        });
        ui.horizontal(|ui| for (m, n) in Move::ALL {
            if ui.selectable_value(&mut l.kind, m, n).changed() {
                (l.min, l.max) = if m == Move::Spin { (-180., 180.) } else { (0., 2.) };
                e.test[k] = 0.;
                e.touch = true;
                e.dirty = true;
            }
        });
        ui.horizontal(|ui| {
            let (u, r) = (l.kind.unit(), if l.kind == Move::Spin { 360. } else { 100. });
            ui.label("最低");
            edit!(e, ui.add(DragValue::new(&mut l.min).range(-r..=0.).speed(0.05).max_decimals(2).suffix(u)));
            ui.label("最高");
            edit!(e, ui.add(DragValue::new(&mut l.max).range(0.01..=r).speed(0.05).max_decimals(2).suffix(u)));
            if l.kind == Move::Up { edit!(e, ui.checkbox(&mut l.body, "畫出台身").on_hover_text("地面升降台打勾；吊掛的螢幕不要打勾")); }
        });
        ui.horizontal(|ui| {
            ui.label("試動");
            ui.spacing_mut().slider_width = 180.;
            if ui.add(egui::Slider::new(&mut e.test[k], l.min..=l.max).max_decimals(2).suffix(l.kind.unit())).changed() { e.touch = true }
        });
        ui.horizontal(|ui| {
            let more = e.sel.iter().filter(|&&i| e.draft.pieces[i].lift != k as i32).count();
            let less = e.sel.iter().filter(|&&i| e.draft.pieces[i].lift == k as i32).count();
            if ui.add_enabled(more > 0, egui::Button::new(format!("加入選取的 {more} 個"))).clicked() { for &i in &e.sel { e.draft.pieces[i].lift = k as i32 } e.edited() }
            if ui.add_enabled(less > 0, egui::Button::new(format!("移出選取的 {less} 個"))).clicked() { for &i in &e.sel { if e.draft.pieces[i].lift == k as i32 { e.draft.pieces[i].lift = -1 } } e.edited() }
            if ui.button("刪除機關").clicked() {
                let l = e.draft.lifts[k].name.clone();
                for p in &mut e.draft.presets { p.values.remove(&l); }
                e.draft.drop_lift(k);
                e.test.remove(k);
                e.lift = None;
                e.edited();
            }
        });
    });
}

fn looks(ui: &mut egui::Ui, e: &mut Editor, cam: view::Camera) {
    ui.label(RichText::new("陣型").strong());
    ui.weak("記住每座機關的位置，播放時一鍵套用。先到「2 機關」試動，再存成陣型。");
    let mut gone = None;
    for (i, p) in e.draft.presets.iter_mut().enumerate() {
        ui.horizontal(|ui| {
            if ui.add(egui::TextEdit::singleline(&mut p.name).desired_width(130.)).changed() { e.dirty = true }
            if ui.button("試看").clicked() { for (l, t) in e.draft.lifts.iter().zip(&mut e.test) { *t = p.values.get(&l.name).copied().unwrap_or(0.).clamp(l.min, l.max) } e.touch = true }
            if ui.button("刪除").clicked() { gone = Some(i) }
        });
    }
    if let Some(i) = gone { e.draft.presets.remove(i); e.dirty = true }
    if ui.add_enabled(!e.draft.lifts.is_empty(), egui::Button::new("把目前試動的位置存成陣型")).clicked() {
        let p = preset(&e.draft, &e.test);
        e.draft.presets.push(p);
        e.dirty = true;
    }
    ui.separator();
    ui.label(RichText::new("視角按鈕").strong());
    ui.weak("沒有設定時，會依舞台大小自動產生。");
    let mut gone = None;
    for (i, v) in e.draft.views.iter_mut().enumerate() {
        ui.horizontal(|ui| {
            if ui.add(egui::TextEdit::singleline(&mut v.name).desired_width(130.)).changed() { e.dirty = true }
            if ui.button("換成目前視角").clicked() { *v = cam.view(&v.name); e.dirty = true }
            if ui.button("刪除").clicked() { gone = Some(i) }
        });
    }
    if let Some(i) = gone { e.draft.views.remove(i); e.dirty = true }
    if ui.button("把目前視角存成按鈕").clicked() {
        // 第一次自訂時，保留自動產生的那幾個
        if e.draft.views.is_empty() { e.draft.views = e.draft.views(&e.shape) }
        let n = e.draft.views.len() + 1;
        e.draft.views.push(cam.view(&format!("視角 {n}")));
        e.dirty = true;
    }
}

pub fn preset(s: &Stage, h: &[f32]) -> Preset {
    let name = (1..).map(|i| format!("陣型 {i}")).find(|n| s.presets.iter().all(|p| p.name != *n)).unwrap();
    Preset { name, values: s.lifts.iter().map(|l| l.name.clone()).zip(h.iter().copied()).collect() }
}

fn pieces(ui: &mut egui::Ui, e: &mut Editor) {
    let unused = e.draft.pieces.iter().filter(|p| p.screen < 0).count();
    egui::CollapsingHeader::new(format!("模型零件　{} 個，未使用 {unused} 個", e.draft.pieces.len())).id_salt("pieces").default_open(true).show(ui, |ui| {
        ui.weak("在 3D 畫面點一下就能選取，按住 Shift 可多選");
        ui.horizontal(|ui| {
            ui.label("搜尋");
            ui.add(egui::TextEdit::singleline(&mut e.filter).desired_width(100.));
            ui.checkbox(&mut e.unused, "顯示未使用的");
        });
        ui.horizontal_wrapped(|ui| {
            let some = !e.sel.is_empty();
            if ui.button("看全部").clicked() { e.aim = Some(false) }
            if ui.add_enabled(some, egui::Button::new("對準選取的")).clicked() { e.aim = Some(true) }
            if ui.add_enabled(some, egui::Button::new("隱藏選取的")).on_hover_text("屋頂、牆面擋住時先藏起來，只影響後台畫面").clicked() { e.hidden.append(&mut e.sel) }
            if ui.add_enabled(some, egui::Button::new("只看選取的")).clicked() { e.hidden = (0..e.draft.pieces.len()).filter(|i| !e.sel.contains(i)).collect(); e.aim = Some(true) }
            if ui.add_enabled(!e.hidden.is_empty(), egui::Button::new(format!("顯示全部（藏了 {}）", e.hidden.len()))).clicked() { e.hidden.clear() }
        });
        let f = e.filter.to_lowercase();
        let list: Vec<usize> = (0..e.draft.pieces.len()).filter(|&i| (e.unused || e.draft.pieces[i].screen >= 0) && (f.is_empty() || e.draft.pieces[i].name.to_lowercase().contains(&f))).collect();
        ui.horizontal_wrapped(|ui| {
            if ui.button("全選清單").clicked() { e.sel = list.iter().copied().collect() }
            if ui.button("取消選取").clicked() { e.sel.clear() }
            let some = !e.sel.is_empty();
            if ui.add_enabled(some, egui::Button::new("當佈景／取消")).on_hover_text("不是螢幕、但想在舞台上看到的零件").clicked() {
                let on = !e.sel.iter().all(|&i| e.draft.pieces[i].show);
                for &i in &e.sel { e.draft.pieces[i].show = on }
                e.edited();
            }
            if ui.add_enabled(some, egui::Button::new(format!("刪除選取的 {} 個", e.sel.len()))).clicked() {
                let sel = std::mem::take(&mut e.sel);
                e.drop_pieces(|i| sel.contains(&i));
            }
        });
        let row = ui.text_style_height(&egui::TextStyle::Button) + 4.;
        egui::ScrollArea::vertical().id_salt("pieces").max_height(240.).auto_shrink([false, true]).show_rows(ui, row, list.len(), |ui, r| for &i in &list[r] {
            let p = &e.draft.pieces[i];
            let text = format!("{}{}{}", p.name, names(p, &e.draft), if p.show && p.screen < 0 { "　（佈景）" } else { "" });
            if ui.add(egui::Button::new(text).selected(e.sel.contains(&i)).truncate().frame(false)).clicked() {
                if !ui.input(|i| i.modifiers.shift || i.modifiers.command) { e.sel.clear() }
                if !e.sel.remove(&i) { e.sel.insert(i); }
            }
        });
        let idle: BTreeSet<usize> = (0..e.draft.pieces.len()).filter(|&i| { let p = &e.draft.pieces[i]; p.screen < 0 && !p.show && p.lift < 0 }).collect();
        if !idle.is_empty() && idle.len() < e.draft.pieces.len() && ui.button(format!("清掉沒用到的 {} 個零件", idle.len())).on_hover_text("不是螢幕、佈景、也不屬於機關的零件。設定完再清，檔案會小很多，操作也更順").clicked() { e.drop_pieces(|i| idle.contains(&i)) }
        ui.horizontal(|ui| {
            ui.label("模型太大或太小：全部乘以");
            ui.add(DragValue::new(&mut e.scale).range(0.0001..=10000.).speed(0.01));
            if ui.button("套用").clicked() && e.scale != 1. {
                let k = e.scale;
                for p in e.draft.pieces.iter_mut().filter(|p| p.size.is_none()) {
                    for q in p.vertices.chunks_exact_mut(5) { for x in &mut q[..3] { *x *= k } }
                    p.at = p.at.map(|x| x * k);
                }
                e.scale = 1.;
                e.aim = Some(false);
                e.edited();
            }
        });
    });
}
