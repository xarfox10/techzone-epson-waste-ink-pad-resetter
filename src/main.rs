#![cfg_attr(windows, windows_subsystem = "windows")]

mod models;
mod printer;
mod snmp;
mod usb;

use eframe::egui::{self, Color32, CornerRadius, RichText, Stroke};
use models::{Evidence, Model};
use printer::{Backup, CounterValue, Device, Link, PracticeMemory, Status};
use std::path::PathBuf;
use std::sync::mpsc::{channel, Receiver, Sender};
use std::sync::{Arc, Mutex};
use std::time::Duration;

const APP_TITLE: &str = "TECH-ZONE Mabinay Epson Waste Ink Pad Resetter";

// ------------------------------------------------------------------ colours

const BG: Color32 = Color32::from_rgb(0x14, 0x18, 0x22);
const PANEL: Color32 = Color32::from_rgb(0x1b, 0x21, 0x2e);
const CARD: Color32 = Color32::from_rgb(0x23, 0x2b, 0x3b);
const LINE: Color32 = Color32::from_rgb(0x33, 0x3d, 0x52);
const TEXT: Color32 = Color32::from_rgb(0xe6, 0xea, 0xf2);
const DIM: Color32 = Color32::from_rgb(0x95, 0xa0, 0xb6);
const ACCENT: Color32 = Color32::from_rgb(0x3c, 0xc4, 0xb0);
const OK: Color32 = Color32::from_rgb(0x5c, 0xd1, 0x7a);
const WARN: Color32 = Color32::from_rgb(0xf2, 0xb1, 0x3c);
const DANGER: Color32 = Color32::from_rgb(0xec, 0x5b, 0x5b);

// ------------------------------------------------------------------ worker

enum Job {
    Scan,
    Identify,
    Read,
    Reset,
    Restore(Backup),
    FindCodes,
    TempUnlock,
}

enum Msg {
    Log(String),
    Found(Vec<Device>),
    Model(String),
    Status(Status),
    Counters(Vec<CounterValue>),
    CodesFound(Vec<[u8; 2]>),
    BackupSaved(String),
    Success(String),
    Fail(String),
    Done,
}

#[derive(Clone, Copy, PartialEq)]
enum LogKind {
    Info,
    Good,
    Bad,
}

type LinkCache = Arc<Mutex<Option<(Device, Link)>>>;

struct App {
    devices: Vec<Device>,
    selected: Option<usize>,
    ip_input: String,
    models: Vec<Model>,
    model_idx: Option<usize>,
    detected: Option<String>,
    status: Option<Status>,
    counters: Option<Vec<CounterValue>>,
    busy: Option<String>,
    log: Vec<(String, LogKind)>,
    banner: Option<(String, LogKind)>,
    backups: Vec<Backup>,
    confirm_reset: bool,
    understand: bool,
    confirm_restore: Option<usize>,
    confirm_unlock: bool,
    add_model: Option<ModelForm>,
    practice: PracticeMemory,
    links: LinkCache,
    tx: Sender<Msg>,
    rx: Receiver<Msg>,
    screenshot: Option<PathBuf>,
    frames: u32,
    shot_requested: bool,
    styled: bool,
    pending_read: bool,
}

#[derive(Default)]
struct ModelForm {
    name: String,
    read_key: String,
    write_key: String,
    main_addrs: String,
    main_div: String,
    border_addrs: String,
    border_div: String,
    reset: String,
    error: Option<String>,
}

impl App {
    fn new(screenshot: Option<PathBuf>) -> Self {
        let (tx, rx) = channel();
        let mut models = models::built_in();
        models.extend(printer::load_custom_models());
        let mut app = App {
            devices: vec![Device::Practice],
            selected: None,
            ip_input: String::new(),
            models,
            model_idx: None,
            detected: None,
            status: None,
            counters: None,
            busy: None,
            log: Vec::new(),
            banner: None,
            backups: printer::load_backups(),
            confirm_reset: false,
            understand: false,
            confirm_restore: None,
            confirm_unlock: false,
            add_model: None,
            practice: printer::new_practice_memory(),
            links: Arc::new(Mutex::new(None)),
            tx,
            rx,
            screenshot,
            frames: 0,
            shot_requested: false,
            styled: false,
            pending_read: false,
        };
        for p in usb::list_devices() {
            app.devices.push(Device::Usb { path: p });
        }
        app.push_log("Ready. Choose a printer on the left, or search for one.", LogKind::Info);
        if app.screenshot.is_some() {
            app.select_device(0, None);
        }
        app
    }

    fn push_log(&mut self, s: impl Into<String>, k: LogKind) {
        self.log.push((s.into(), k));
        if self.log.len() > 400 {
            self.log.remove(0);
        }
    }

    fn device(&self) -> Option<Device> {
        self.selected.and_then(|i| self.devices.get(i).cloned())
    }

    fn model(&self) -> Option<Model> {
        self.model_idx.and_then(|i| self.models.get(i).cloned())
    }

    fn select_device(&mut self, i: usize, ctx: Option<&egui::Context>) {
        self.selected = Some(i);
        self.detected = None;
        self.status = None;
        self.counters = None;
        self.banner = None;
        self.start(Job::Identify, ctx);
    }

    fn start(&mut self, job: Job, ctx: Option<&egui::Context>) {
        if self.busy.is_some() {
            return;
        }
        let dev = self.device();
        let model = self.model();
        let what = match &job {
            Job::Scan => "Searching for printers…",
            Job::Identify => "Asking the printer which model it is…",
            Job::Read => "Reading the ink pad counters…",
            Job::Reset => "Resetting the counters…",
            Job::Restore(_) => "Putting the old values back…",
            Job::FindCodes => "Trying every known code set (read-only)…",
            Job::TempUnlock => "Sending the temporary unlock…",
        };
        if !matches!(job, Job::Scan) && dev.is_none() {
            return;
        }
        if matches!(job, Job::Read | Job::Reset | Job::Restore(_)) && model.is_none() {
            self.banner = Some(("Choose your printer model first.".into(), LogKind::Bad));
            return;
        }
        self.busy = Some(what.into());
        self.push_log(what, LogKind::Info);
        let tx = self.tx.clone();
        let practice = self.practice.clone();
        let links = self.links.clone();
        let ctx = ctx.cloned();
        let models = self.models.clone();
        std::thread::spawn(move || {
            let send = |m: Msg| {
                let _ = tx.send(m);
                if let Some(c) = &ctx {
                    c.request_repaint();
                }
            };
            let w = Worker { dev, practice, links, send: &send };
            if let Err(e) = w.run(job, model, models) {
                send(Msg::Fail(e));
            }
            send(Msg::Done);
        });
    }

    fn poll(&mut self, ctx: &egui::Context) {
        let mut follow_up_read = false;
        while let Ok(m) = self.rx.try_recv() {
            match m {
                Msg::Log(s) => self.push_log(s, LogKind::Info),
                Msg::Found(list) => {
                    let n = list.len();
                    for d in list {
                        if !self.devices.contains(&d) {
                            self.devices.push(d);
                        }
                    }
                    self.push_log(format!("Search finished: {n} printer(s) found."), LogKind::Info);
                }
                Msg::Model(name) => {
                    self.push_log(format!("The printer says it is: {name}"), LogKind::Good);
                    let found = self.models.iter().position(|m| m.matches(&name));
                    let no_codes = models::NO_CODES_YET.iter().any(|n| name.to_uppercase().contains(n));
                    self.detected = Some(name);
                    match found {
                        Some(i) => {
                            self.model_idx = Some(i);
                            self.push_log(format!("Matched to the {} code set.", self.models[i].name), LogKind::Good);
                            follow_up_read = true;
                        }
                        None => {
                            self.model_idx = None;
                            let msg = if no_codes {
                                "No public source has codes for this model yet. Press \"Find my codes\" to test \
                                 every known code set safely (read-only)."
                            } else {
                                "This model is not in the list. Press \"Find my codes\" to test every known code set \
                                 safely (read-only), or add codes with \"Add my own model\"."
                            };
                            self.banner = Some((msg.into(), LogKind::Bad));
                        }
                    }
                }
                Msg::Status(st) => {
                    if let Some((code, text)) = &st.error {
                        self.push_log(format!("Printer reports error {code:#04x}: {text}"), LogKind::Bad);
                    } else if let Some(s) = &st.state {
                        self.push_log(format!("Printer reports: {s}"), LogKind::Good);
                    }
                    self.status = Some(st);
                }
                Msg::Counters(v) => {
                    if let Some(m) = self.model() {
                        for ((name, _), c) in m.counters().iter().zip(&v) {
                            self.push_log(format!("{name}: {} ({:.1} %)", c.raw, c.percent), LogKind::Good);
                        }
                    }
                    self.counters = Some(v);
                }
                Msg::CodesFound(keys) => {
                    if keys.is_empty() {
                        self.push_log("No known code set was accepted by this printer.", LogKind::Bad);
                        self.banner = Some((
                            "The printer refused every known code set. Its firmware may lock the memory: try \
                             \"Temporary unlock\", or enter codes from a trusted source with \"Add my own model\"."
                                .into(),
                            LogKind::Bad,
                        ));
                    } else {
                        let names: Vec<String> = self
                            .models
                            .iter()
                            .filter(|m| keys.contains(&m.read_key))
                            .map(|m| m.name.clone())
                            .collect();
                        let text = format!("The printer accepts the codes of: {}", names.join(", "));
                        self.push_log(text.clone(), LogKind::Good);
                        if self.model().map(|m| !keys.contains(&m.read_key)).unwrap_or(true) {
                            self.model_idx = self.models.iter().position(|m| keys.contains(&m.read_key));
                            self.counters = None;
                            follow_up_read = true;
                        }
                        self.banner = Some((
                            format!("{text}. Selected {} — check the counters before resetting.", self.model().map(|m| m.name).unwrap_or_default()),
                            LogKind::Good,
                        ));
                    }
                }
                Msg::BackupSaved(path) => {
                    self.push_log(format!("Safety backup saved: {path}"), LogKind::Good);
                    self.backups = printer::load_backups();
                }
                Msg::Success(s) => {
                    self.push_log(s.clone(), LogKind::Good);
                    self.banner = Some((s, LogKind::Good));
                }
                Msg::Fail(e) => {
                    self.push_log(e.clone(), LogKind::Bad);
                    self.banner = Some((e, LogKind::Bad));
                }
                Msg::Done => self.busy = None,
            }
        }
        if follow_up_read {
            self.pending_read = true;
        }
        if self.pending_read && self.busy.is_none() {
            self.pending_read = false;
            self.start(Job::Read, Some(ctx));
        } else if self.pending_read {
            ctx.request_repaint_after(Duration::from_millis(50));
        }
    }
}

struct Worker<'a> {
    dev: Option<Device>,
    practice: PracticeMemory,
    links: LinkCache,
    send: &'a dyn Fn(Msg),
}

impl Worker<'_> {
    /// Run `f` on a connected link, keeping it open for the next job.
    fn with_link<T>(&self, f: impl FnOnce(&mut Link) -> Result<T, String>) -> Result<T, String> {
        let dev = self.dev.as_ref().ok_or("No printer chosen.")?;
        let mut guard = self.links.lock().unwrap();
        if guard.as_ref().map(|(d, _)| d != dev).unwrap_or(true) {
            *guard = None;
            *guard = Some((dev.clone(), Link::open(dev, &self.practice)?));
        }
        let link = &mut guard.as_mut().unwrap().1;
        let r = f(link);
        for l in link.take_log() {
            (self.send)(Msg::Log(l));
        }
        if r.is_err() && matches!(dev, Device::Usb { .. }) {
            *guard = None; // reconnect cleanly next time
        }
        r
    }

    fn run(&self, job: Job, model: Option<Model>, models: Vec<Model>) -> Result<(), String> {
        let send = self.send;
        match job {
            Job::Scan => {
                let mut list: Vec<Device> = usb::list_devices().into_iter().map(|p| Device::Usb { path: p }).collect();
                for (ip, name) in snmp::discover(Duration::from_millis(2500)) {
                    list.push(Device::Network { ip, name });
                }
                send(Msg::Found(list));
                Ok(())
            }
            Job::Identify => self.with_link(|link| {
                let name = link.identify();
                if let Ok(st) = link.status() {
                    send(Msg::Status(st));
                }
                send(Msg::Model(name?));
                Ok(())
            }),
            Job::Read => {
                let model = model.unwrap();
                self.with_link(|link| {
                    let v = link.read_all(&model)?;
                    send(Msg::Counters(v));
                    if let Ok(st) = link.status() {
                        send(Msg::Status(st));
                    }
                    Ok(())
                })
            }
            Job::FindCodes => self.with_link(|link| {
                let mut tried: Vec<[u8; 2]> = Vec::new();
                let mut ok = Vec::new();
                for m in &models {
                    if tried.contains(&m.read_key) {
                        continue;
                    }
                    tried.push(m.read_key);
                    let addr = m.main_waste.addrs[0];
                    match link.read_byte(m, addr) {
                        Ok(_) => {
                            send(Msg::Log(format!("  codes {:?} ({}): accepted", m.read_key, m.name)));
                            ok.push(m.read_key);
                        }
                        Err(_) => send(Msg::Log(format!("  codes {:?} ({}): refused", m.read_key, m.name))),
                    }
                }
                send(Msg::CodesFound(ok));
                Ok(())
            }),
            Job::Reset => {
                let model = model.unwrap();
                let dev = self.dev.clone().unwrap();
                if !model.can_write() {
                    return Err("This code set has no write key, so it can only read counters.".into());
                }
                self.with_link(|link| {
                    // 1. Read everything we are about to change, and keep it.
                    let mut values = Vec::new();
                    for a in model.touched_cells() {
                        values.push((a, link.read_byte(&model, a)?));
                    }
                    let backup = Backup {
                        when: printer::now_text(),
                        device: dev.clone(),
                        model: model.name.clone(),
                        values,
                        file: String::new(),
                    };
                    let path = printer::save_backup(&backup)
                        .map_err(|e| format!("Could not save the safety backup, so nothing was changed: {e}"))?;
                    send(Msg::BackupSaved(path));
                    // 2. Write the reset values, each one checked by reading it back.
                    for (a, v) in &model.reset {
                        link.write_byte(&model, *a, *v).map_err(|e| {
                            format!("{e} (Stopped. Use \"Put these values back\" below to undo what was changed.)")
                        })?;
                        send(Msg::Log(format!("Cell {a:#04X} set to {v} and checked.")));
                    }
                    // 3. Clear the "pad full" flag bit where the model has one.
                    for (a, mask) in &model.commit_masks {
                        let old = link.read_byte(&model, *a)?;
                        let new = old & mask;
                        if new != old {
                            link.write_byte(&model, *a, new)?;
                            send(Msg::Log(format!("Flag cell {a:#05X}: {old:#04x} -> {new:#04x} (pad-full bit cleared).")));
                        }
                    }
                    // 4. Read back.
                    send(Msg::Counters(link.read_all(&model)?));
                    send(Msg::Success(
                        "Done! Counters are back to 0 and every cell was checked. Now turn the printer OFF, wait \
                         10 seconds, and turn it ON again."
                            .into(),
                    ));
                    Ok(())
                })
            }
            Job::Restore(b) => {
                let model = model.unwrap();
                self.with_link(|link| {
                    for (a, v) in &b.values {
                        link.write_byte(&model, *a, *v)?;
                    }
                    send(Msg::Counters(link.read_all(&model)?));
                    send(Msg::Success(format!("Restored the values saved on {}. Restart the printer.", b.when)));
                    Ok(())
                })
            }
            Job::TempUnlock => self.with_link(|link| {
                let st = link.status()?;
                let serial = st.serial.clone().ok_or(
                    "The printer did not report its serial number, which the temporary unlock needs.".to_string(),
                )?;
                send(Msg::Log(format!("Serial number reported by the printer: {serial}")));
                link.temporary_reset(&serial)?;
                if let Ok(st) = link.status() {
                    send(Msg::Status(st));
                }
                send(Msg::Success(
                    "The printer accepted the temporary unlock. It should print again for a while; this does not \
                     change the counters, so it may come back."
                        .into(),
                ));
                Ok(())
            }),
        }
    }
}

// ------------------------------------------------------------------ ui helpers

fn card(ui: &mut egui::Ui, add: impl FnOnce(&mut egui::Ui)) {
    egui::Frame::new()
        .fill(CARD)
        .stroke(Stroke::new(1.0, LINE))
        .corner_radius(CornerRadius::same(10))
        .inner_margin(egui::Margin::same(14))
        .show(ui, |ui| {
            ui.set_width(ui.available_width());
            add(ui);
        });
}

fn step_title(ui: &mut egui::Ui, n: &str, title: &str) {
    ui.horizontal(|ui| {
        let (rect, _) = ui.allocate_exact_size(egui::vec2(24.0, 24.0), egui::Sense::hover());
        ui.painter().circle_filled(rect.center(), 12.0, ACCENT);
        ui.painter().text(rect.center(), egui::Align2::CENTER_CENTER, n, egui::FontId::proportional(13.0), BG);
        ui.label(RichText::new(title).size(16.0).strong().color(TEXT));
    });
    ui.add_space(6.0);
}

fn big_button(ui: &mut egui::Ui, text: &str, fill: Color32, enabled: bool) -> egui::Response {
    let b = egui::Button::new(RichText::new(text).size(15.0).strong().color(if enabled { BG } else { DIM }))
        .fill(if enabled { fill } else { LINE })
        .corner_radius(CornerRadius::same(8))
        .min_size(egui::vec2(180.0, 40.0));
    ui.add_enabled(enabled, b)
}

fn small_button(ui: &mut egui::Ui, text: &str, enabled: bool) -> egui::Response {
    ui.add_enabled(
        enabled,
        egui::Button::new(RichText::new(text).size(13.0).color(TEXT))
            .fill(PANEL)
            .stroke(Stroke::new(1.0, LINE))
            .corner_radius(CornerRadius::same(6))
            .min_size(egui::vec2(0.0, 30.0)),
    )
}

fn badge(ui: &mut egui::Ui, text: &str, color: Color32) {
    egui::Frame::new()
        .fill(color.gamma_multiply(0.18))
        .stroke(Stroke::new(1.0, color))
        .corner_radius(CornerRadius::same(10))
        .inner_margin(egui::Margin::symmetric(8, 2))
        .show(ui, |ui| {
            ui.label(RichText::new(text).size(11.0).strong().color(color));
        });
}

fn gauge(ui: &mut egui::Ui, title: &str, v: Option<CounterValue>, estimated: bool) {
    egui::Frame::new()
        .fill(PANEL)
        .stroke(Stroke::new(1.0, LINE))
        .corner_radius(CornerRadius::same(10))
        .inner_margin(egui::Margin::same(12))
        .show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.label(RichText::new(title).color(DIM).size(13.0));
            let (pct_text, color, frac, raw) = match v {
                Some(v) => {
                    let c = if v.percent >= 100.0 {
                        DANGER
                    } else if v.percent >= 80.0 {
                        WARN
                    } else {
                        OK
                    };
                    let p = if estimated { format!("~{:.1} %", v.percent) } else { format!("{:.1} %", v.percent) };
                    (p, c, (v.percent / 100.0).clamp(0.0, 1.0) as f32, format!("raw value {}", v.raw))
                }
                None => ("— %".into(), DIM, 0.0, "not read yet".into()),
            };
            ui.label(RichText::new(pct_text).size(30.0).strong().color(color));
            let (rect, _) = ui.allocate_exact_size(egui::vec2(ui.available_width(), 10.0), egui::Sense::hover());
            ui.painter().rect_filled(rect, CornerRadius::same(5), LINE);
            let mut fill = rect;
            fill.set_width(rect.width() * frac);
            if frac > 0.0 {
                ui.painter().rect_filled(fill, CornerRadius::same(5), color);
            }
            ui.add_space(4.0);
            let status = match v {
                Some(v) if v.percent >= 100.0 => "FULL",
                Some(v) if v.percent >= 80.0 => "Almost full",
                Some(_) => "OK",
                None => "",
            };
            ui.horizontal(|ui| {
                ui.label(RichText::new(raw).size(12.0).color(DIM));
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    ui.label(RichText::new(status).size(12.0).strong().color(color));
                });
            });
        });
}

// ------------------------------------------------------------------ app

impl eframe::App for App {
    fn ui(&mut self, ui: &mut egui::Ui, _frame: &mut eframe::Frame) {
        let ctx = ui.ctx().clone();
        if !self.styled {
            self.styled = true;
            apply_style(&ctx);
        }
        self.poll(&ctx);
        if self.busy.is_some() {
            ctx.request_repaint_after(Duration::from_millis(100));
        }

        self.top_bar(ui);
        self.log_panel(ui);
        self.device_panel(ui, &ctx);
        egui::CentralPanel::default()
            .frame(egui::Frame::new().fill(BG).inner_margin(egui::Margin::same(18)))
            .show(ui, |ui| {
                egui::ScrollArea::vertical().auto_shrink([false, false]).show(ui, |ui| {
                    self.main_area(ui, &ctx);
                });
            });

        self.reset_dialog(&ctx);
        self.restore_dialog(&ctx);
        self.unlock_dialog(&ctx);
        self.add_model_dialog(&ctx);
        self.screenshot_step(&ctx);
    }
}

impl App {
    fn top_bar(&mut self, ui: &mut egui::Ui) {
        egui::Panel::top("top")
            .frame(egui::Frame::new().fill(PANEL).inner_margin(egui::Margin::symmetric(18, 12)))
            .show(ui, |ui| {
                ui.horizontal(|ui| {
                    // Simple printer mark: a body, a paper slot and an ink drop.
                    let (rect, _) = ui.allocate_exact_size(egui::vec2(38.0, 38.0), egui::Sense::hover());
                    let p = ui.painter();
                    p.rect_filled(rect, CornerRadius::same(9), Color32::from_rgb(0x1f, 0x3b, 0x3c));
                    let body = egui::Rect::from_center_size(rect.center() + egui::vec2(0.0, 3.0), egui::vec2(26.0, 14.0));
                    p.rect_filled(body, CornerRadius::same(3), ACCENT);
                    let paper = egui::Rect::from_center_size(rect.center() + egui::vec2(0.0, -7.0), egui::vec2(14.0, 8.0));
                    p.rect_filled(paper, CornerRadius::same(1), TEXT);
                    p.circle_filled(body.center() + egui::vec2(7.0, 0.0), 2.5, BG);
                    ui.add_space(4.0);
                    ui.vertical(|ui| {
                        ui.horizontal(|ui| {
                            ui.label(RichText::new("TECH-ZONE").size(21.0).strong().color(ACCENT));
                            ui.label(RichText::new("Mabinay").size(21.0).strong().color(TEXT));
                        });
                        ui.label(RichText::new("Epson Waste Ink Pad Resetter").size(13.0).color(DIM));
                    });
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        if let Some(b) = &self.busy {
                            ui.label(RichText::new(b).color(ACCENT));
                            ui.add(egui::Spinner::new().color(ACCENT));
                        }
                    });
                });
            });
    }

    fn log_panel(&mut self, ui: &mut egui::Ui) {
        egui::Panel::bottom("log")
            .resizable(true)
            .default_size(120.0)
            .frame(egui::Frame::new().fill(PANEL).inner_margin(egui::Margin::symmetric(14, 8)))
            .show(ui, |ui| {
                ui.label(RichText::new("Activity").strong().color(DIM));
                egui::ScrollArea::vertical().stick_to_bottom(true).auto_shrink([false, false]).show(ui, |ui| {
                    for (line, k) in &self.log {
                        let c = match k {
                            LogKind::Info => DIM,
                            LogKind::Good => OK,
                            LogKind::Bad => DANGER,
                        };
                        ui.label(RichText::new(line).monospace().size(12.0).color(c));
                    }
                });
            });
    }

    fn device_panel(&mut self, ui: &mut egui::Ui, ctx: &egui::Context) {
        egui::Panel::left("devices")
            .resizable(false)
            .exact_size(280.0)
            .frame(egui::Frame::new().fill(PANEL).inner_margin(egui::Margin::same(16)))
            .show(ui, |ui| {
                step_title(ui, "1", "Choose your printer");
                let idle = self.busy.is_none();
                if ui
                    .add_enabled(
                        idle,
                        egui::Button::new(RichText::new("Search for printers").color(TEXT))
                            .fill(CARD)
                            .min_size(egui::vec2(ui.available_width(), 34.0)),
                    )
                    .clicked()
                {
                    self.start(Job::Scan, Some(ctx));
                }
                ui.add_space(8.0);
                let mut clicked = None;
                egui::ScrollArea::vertical().max_height(260.0).show(ui, |ui| {
                    for (i, d) in self.devices.iter().enumerate() {
                        let sel = self.selected == Some(i);
                        let fill = if sel { Color32::from_rgb(0x1f, 0x3b, 0x3c) } else { CARD };
                        let stroke = if sel { Stroke::new(1.5, ACCENT) } else { Stroke::new(1.0, LINE) };
                        let resp = egui::Frame::new()
                            .fill(fill)
                            .stroke(stroke)
                            .corner_radius(CornerRadius::same(8))
                            .inner_margin(egui::Margin::same(10))
                            .show(ui, |ui| {
                                ui.set_width(ui.available_width());
                                ui.label(RichText::new(d.kind()).size(10.0).strong().color(ACCENT));
                                ui.label(RichText::new(d.label()).color(TEXT));
                            })
                            .response
                            .interact(egui::Sense::click());
                        if resp.clicked() && idle {
                            clicked = Some(i);
                        }
                        ui.add_space(6.0);
                    }
                });
                if let Some(i) = clicked {
                    self.select_device(i, Some(ctx));
                }
                ui.add_space(8.0);
                ui.label(RichText::new("Wi-Fi printer? Type its network address:").size(12.0).color(DIM));
                ui.horizontal(|ui| {
                    ui.add(egui::TextEdit::singleline(&mut self.ip_input).hint_text("192.168.1.25").desired_width(160.0));
                    if ui.add_enabled(idle, egui::Button::new("Add")).clicked() && !self.ip_input.trim().is_empty() {
                        let d = Device::Network { ip: self.ip_input.trim().to_string(), name: String::new() };
                        let i = match self.devices.iter().position(|x| *x == d) {
                            Some(i) => i,
                            None => {
                                self.devices.push(d);
                                self.devices.len() - 1
                            }
                        };
                        self.select_device(i, Some(ctx));
                    }
                });
                ui.add_space(10.0);
                ui.label(
                    RichText::new(
                        "USB printers show up here by themselves when plugged in and turned on (press Search \
                         again after plugging in). The practice printer is pretend, so you can try every button \
                         safely first.",
                    )
                    .size(12.0)
                    .color(DIM),
                );
            });
    }

    fn model_combo(&mut self, ui: &mut egui::Ui) {
        let current = self.model().map(|m| m.name).unwrap_or_else(|| "choose a model…".into());
        let before = self.model_idx;
        egui::ComboBox::from_id_salt("model")
            .selected_text(current)
            .width(230.0)
            .height(420.0)
            .show_ui(ui, |ui| {
                let sections: [(&str, Box<dyn Fn(&Model) -> bool>); 3] = [
                    ("COMMON IN THE PHILIPPINES", Box::new(|m: &Model| m.priority && !m.custom)),
                    ("MORE MODELS", Box::new(|m: &Model| !m.priority && !m.custom)),
                    ("MY OWN MODELS", Box::new(|m: &Model| m.custom)),
                ];
                for (title, filter) in sections.iter() {
                    let idx: Vec<usize> = (0..self.models.len()).filter(|i| filter(&self.models[*i])).collect();
                    if idx.is_empty() {
                        continue;
                    }
                    ui.label(RichText::new(*title).size(10.0).strong().color(ACCENT));
                    for i in idx {
                        let m = &self.models[i];
                        let mut label = m.name.clone();
                        if !m.aliases.is_empty() {
                            let shown: Vec<&str> = m.aliases.iter().take(4).map(|s| s.as_str()).collect();
                            let more = if m.aliases.len() > 4 { ", …" } else { "" };
                            label.push_str(&format!("  ({}{more})", shown.join(", ")));
                        }
                        ui.selectable_value(&mut self.model_idx, Some(i), label);
                    }
                    if *title == "COMMON IN THE PHILIPPINES" {
                        for n in models::NO_CODES_YET {
                            ui.label(RichText::new(format!("{n}  — no public codes yet, use Find my codes")).size(12.0).color(DIM));
                        }
                    }
                    ui.separator();
                }
            });
        if self.model_idx != before {
            self.counters = None;
        }
    }

    fn main_area(&mut self, ui: &mut egui::Ui, ctx: &egui::Context) {
        let idle = self.busy.is_none();
        if let Some((text, k)) = &self.banner {
            let (fill, c) = match k {
                LogKind::Good => (Color32::from_rgb(0x1d, 0x3a, 0x2a), OK),
                LogKind::Bad => (Color32::from_rgb(0x42, 0x22, 0x26), DANGER),
                LogKind::Info => (CARD, TEXT),
            };
            egui::Frame::new()
                .fill(fill)
                .stroke(Stroke::new(1.0, c))
                .corner_radius(CornerRadius::same(8))
                .inner_margin(egui::Margin::same(10))
                .show(ui, |ui| {
                    ui.set_width(ui.available_width());
                    ui.label(RichText::new(text).color(c));
                });
            ui.add_space(12.0);
        }

        // Step 2: model
        let has_device = self.selected.is_some();
        card(ui, |ui| {
            step_title(ui, "2", "Printer model and status");
            egui::Grid::new("facts").num_columns(2).spacing([12.0, 6.0]).show(ui, |ui| {
                ui.label(RichText::new("The printer says:").color(DIM));
                let t = match (&self.detected, has_device) {
                    (Some(d), _) => d.clone(),
                    (None, true) if self.busy.is_some() => "asking…".into(),
                    (None, true) => "no answer".into(),
                    (None, false) => "no printer chosen yet".into(),
                };
                ui.label(RichText::new(t).strong().color(TEXT));
                ui.end_row();

                ui.label(RichText::new("Printer status:").color(DIM));
                match &self.status {
                    Some(st) => match &st.error {
                        Some((_, text)) => {
                            ui.label(RichText::new(text).strong().color(if st.pad_full() { DANGER } else { WARN }));
                        }
                        None => {
                            ui.label(RichText::new(st.state.clone().unwrap_or("OK".into())).strong().color(OK));
                        }
                    },
                    None => {
                        ui.label(RichText::new("—").color(DIM));
                    }
                }
                ui.end_row();

                ui.label(RichText::new("Codes to use:").color(DIM));
                ui.horizontal(|ui| {
                    self.model_combo(ui);
                    if ui.button("Add my own model…").clicked() {
                        self.add_model = Some(ModelForm::default());
                    }
                });
                ui.end_row();
            });
            if let Some(m) = self.model() {
                ui.add_space(6.0);
                ui.horizontal_wrapped(|ui| {
                    match m.evidence {
                        Evidence::TestedOnPrinter => badge(ui, "TESTED ON REAL PRINTERS", OK),
                        Evidence::Database => badge(ui, "FROM PUBLIC DATABASE", WARN),
                        Evidence::Mine => badge(ui, "MY OWN CODES", ACCENT),
                    }
                    if m.percent_estimated {
                        badge(ui, "% IS AN ESTIMATE", DIM);
                    }
                });
                if !m.note.is_empty() {
                    ui.label(RichText::new(&m.note).size(12.0).color(DIM));
                }
            }
            ui.add_space(6.0);
            ui.horizontal(|ui| {
                if small_button(ui, "Find my codes (safe, read-only)", idle && has_device).clicked() {
                    self.start(Job::FindCodes, Some(ctx));
                }
                ui.label(
                    RichText::new("Tests every known code set by reading only. Nothing is changed.")
                        .size(12.0)
                        .color(DIM),
                );
            });
        });
        ui.add_space(12.0);

        // Step 3: counters
        let model = self.model();
        card(ui, |ui| {
            step_title(ui, "3", "Waste ink pad counters");
            let names: Vec<&str> = match &model {
                Some(m) => m.counters().iter().map(|(n, _)| *n).collect(),
                None => vec!["Main pad", "Borderless pad"],
            };
            let est = model.as_ref().map(|m| m.percent_estimated).unwrap_or(false);
            let vals = self.counters.clone().unwrap_or_default();
            ui.columns(names.len(), |cols| {
                for (i, n) in names.iter().enumerate() {
                    gauge(&mut cols[i], n, vals.get(i).copied(), est);
                }
            });
            ui.add_space(12.0);
            let ready = idle && has_device && model.is_some();
            let can_write = model.as_ref().map(|m| m.can_write()).unwrap_or(false);
            ui.horizontal(|ui| {
                if big_button(ui, "Read counters", ACCENT, ready).clicked() {
                    self.start(Job::Read, Some(ctx));
                }
                ui.add_space(8.0);
                if big_button(ui, "Reset counters to 0", DANGER, ready && can_write && self.counters.is_some()).clicked() {
                    self.understand = false;
                    self.confirm_reset = true;
                }
                ui.add_space(8.0);
                if small_button(ui, "Temporary unlock (locked printers)", idle && has_device).clicked() {
                    self.confirm_unlock = true;
                }
            });
            if model.is_some() && !can_write {
                ui.label(RichText::new("This code set can only read (no write key).").size(12.0).color(WARN));
            } else if ready && self.counters.is_none() {
                ui.label(RichText::new("Read the counters once before resetting.").size(12.0).color(DIM));
            }
        });
        ui.add_space(12.0);

        // Step 4: backups
        card(ui, |ui| {
            step_title(ui, "4", "Safety backups (undo)");
            if self.backups.is_empty() {
                ui.label(RichText::new("No backups yet. One is saved automatically before every reset.").color(DIM));
            }
            let mut restore = None;
            for (i, b) in self.backups.iter().take(4).enumerate() {
                ui.horizontal(|ui| {
                    ui.label(RichText::new(format!("{} · {} · {}", b.when, b.model, b.device.label())).color(TEXT));
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        let ok = idle && has_device && model.as_ref().map(|m| m.can_write()).unwrap_or(false);
                        if ui.add_enabled(ok, egui::Button::new("Put these values back")).clicked() {
                            restore = Some(i);
                        }
                    });
                });
            }
            if restore.is_some() {
                self.confirm_restore = restore;
            }
        });
        ui.add_space(12.0);

        // How a reset works, in plain steps.
        card(ui, |ui| {
            ui.label(RichText::new("How the reset works").strong().color(TEXT));
            for line in [
                "1. The app opens the printer's maintenance channel (over the USB cable or Wi-Fi).",
                "2. It asks the printer its model and status (status shows \"waste ink pad full\" when that is the problem).",
                "3. It reads the counters with the model's read code. A wrong code is simply refused, nothing changes.",
                "4. It saves every cell it will touch to a backup file, then writes the new values with the write code.",
                "5. Each write is read back and compared, so a printer that only pretends to accept it is caught.",
                "6. You turn the printer off and on, and it starts from 0 %.",
            ] {
                ui.label(RichText::new(line).size(12.5).color(DIM));
            }
        });
        ui.add_space(12.0);

        // Advice
        egui::Frame::new()
            .fill(Color32::from_rgb(0x33, 0x2b, 0x1a))
            .stroke(Stroke::new(1.0, WARN))
            .corner_radius(CornerRadius::same(10))
            .inner_margin(egui::Margin::same(12))
            .show(ui, |ui| {
                ui.set_width(ui.available_width());
                ui.label(RichText::new("Before you reset").strong().color(WARN));
                ui.label(
                    RichText::new(
                        "The counter exists because the sponge pads inside really fill up with ink. Resetting the \
                         number does not empty them. Clean or replace the pads, or fit an outside waste-ink bottle, \
                         or ink may leak out under the printer.",
                    )
                    .color(TEXT)
                    .size(13.0),
                );
            });
    }

    fn reset_dialog(&mut self, ctx: &egui::Context) {
        if !self.confirm_reset {
            return;
        }
        let modal = egui::Modal::new(egui::Id::unique("confirm_reset")).show(ctx, |ui| {
            ui.set_width(440.0);
            ui.label(RichText::new("Reset the waste ink pad counters?").size(18.0).strong());
            ui.add_space(6.0);
            let m = self.model();
            let name = m.as_ref().map(|m| m.name.clone()).unwrap_or_default();
            let cells = m.as_ref().map(|m| m.reset.len() + m.commit_masks.len()).unwrap_or(0);
            ui.label(format!(
                "Printer: {}\nCodes: {name}\n\nThe app will first save the current values as a backup, then set {cells} \
                 memory cells and check each one.",
                self.device().map(|d| d.label()).unwrap_or_default()
            ));
            ui.add_space(8.0);
            ui.checkbox(&mut self.understand, "I understand the pads still hold old ink and I will take care of them.");
            ui.add_space(10.0);
            let mut close = false;
            ui.horizontal(|ui| {
                if big_button(ui, "Yes, reset to 0", DANGER, self.understand).clicked() {
                    close = true;
                    self.start(Job::Reset, Some(ctx));
                }
                if ui.button("Cancel").clicked() {
                    close = true;
                }
            });
            close
        });
        if modal.inner || modal.should_close() {
            self.confirm_reset = false;
        }
    }

    fn unlock_dialog(&mut self, ctx: &egui::Context) {
        if !self.confirm_unlock {
            return;
        }
        let modal = egui::Modal::new(egui::Id::unique("confirm_unlock")).show(ctx, |ui| {
            ui.set_width(440.0);
            ui.label(RichText::new("Temporary unlock").size(18.0).strong());
            ui.add_space(6.0);
            ui.label(
                "For printers whose firmware refuses the normal reset. The app asks the printer for its serial \
                 number and sends the printer's own \"reset waste\" service command. It does not change the counter \
                 memory, and it has been reported to work over Wi-Fi; over USB it is untested.",
            );
            ui.add_space(10.0);
            let mut close = false;
            ui.horizontal(|ui| {
                if big_button(ui, "Send temporary unlock", ACCENT, true).clicked() {
                    close = true;
                    self.start(Job::TempUnlock, Some(ctx));
                }
                if ui.button("Cancel").clicked() {
                    close = true;
                }
            });
            close
        });
        if modal.inner || modal.should_close() {
            self.confirm_unlock = false;
        }
    }

    fn restore_dialog(&mut self, ctx: &egui::Context) {
        let Some(i) = self.confirm_restore else { return };
        let Some(b) = self.backups.get(i).cloned() else {
            self.confirm_restore = None;
            return;
        };
        let modal = egui::Modal::new(egui::Id::unique("confirm_restore")).show(ctx, |ui| {
            ui.set_width(420.0);
            ui.label(RichText::new("Put the backed-up values back?").size(18.0).strong());
            ui.label(format!("Saved {} from {} using the {} codes.", b.when, b.device.label(), b.model));
            if Some(&b.device) != self.device().as_ref() {
                ui.label(RichText::new("This backup was made on a different printer than the one chosen now!").color(WARN));
            }
            ui.add_space(10.0);
            let mut close = false;
            ui.horizontal(|ui| {
                if big_button(ui, "Put back", ACCENT, true).clicked() {
                    close = true;
                    self.start(Job::Restore(b.clone()), Some(ctx));
                }
                if ui.button("Cancel").clicked() {
                    close = true;
                }
            });
            close
        });
        if modal.inner || modal.should_close() {
            self.confirm_restore = None;
        }
    }

    fn add_model_dialog(&mut self, ctx: &egui::Context) {
        let Some(form) = self.add_model.as_mut() else { return };
        let mut saved: Option<Model> = None;
        let modal = egui::Modal::new(egui::Id::unique("add_model")).show(ctx, |ui| {
            ui.set_width(460.0);
            ui.label(RichText::new("Add my own model").size(18.0).strong());
            ui.label(
                RichText::new("Fill this in from a trusted source for your exact printer. Numbers can be written as 48 or 0x30.")
                    .size(12.0)
                    .color(DIM),
            );
            ui.add_space(6.0);
            egui::Grid::new("form").num_columns(2).spacing([10.0, 6.0]).show(ui, |ui| {
                let row = |ui: &mut egui::Ui, label: &str, v: &mut String, hint: &str| {
                    ui.label(label);
                    ui.add(egui::TextEdit::singleline(v).hint_text(hint).desired_width(280.0));
                    ui.end_row();
                };
                row(ui, "Model name", &mut form.name, "L121");
                row(ui, "Read key (2 numbers)", &mut form.read_key, "74, 54");
                row(ui, "Write key (8 letters)", &mut form.write_key, "leave empty to only read");
                row(ui, "Main pad cells", &mut form.main_addrs, "0x30, 0x31, 0x2F");
                row(ui, "Main pad divider", &mut form.main_div, "63.46");
                row(ui, "Borderless cells", &mut form.border_addrs, "optional");
                row(ui, "Borderless divider", &mut form.border_div, "optional");
                row(ui, "Reset values", &mut form.reset, "0x30=0, 0x31=0, 0x36=94");
            });
            if let Some(e) = &form.error {
                ui.label(RichText::new(e).color(DANGER));
            }
            ui.add_space(8.0);
            let mut close = false;
            ui.horizontal(|ui| {
                if ui.button("Save model").clicked() {
                    match form_to_model(form) {
                        Ok(m) => {
                            saved = Some(m);
                            close = true;
                        }
                        Err(e) => form.error = Some(e),
                    }
                }
                if ui.button("Cancel").clicked() {
                    close = true;
                }
            });
            close
        });
        if modal.inner || modal.should_close() {
            self.add_model = None;
        }
        if let Some(m) = saved {
            self.models.retain(|x| !(x.custom && x.name == m.name));
            self.models.push(m);
            let mine: Vec<Model> = self.models.iter().filter(|m| m.custom).cloned().collect();
            match printer::save_custom_models(&mine) {
                Ok(()) => self.push_log("Your model was saved.", LogKind::Good),
                Err(e) => self.push_log(format!("Could not save your model: {e}"), LogKind::Bad),
            }
            self.model_idx = Some(self.models.len() - 1);
            self.counters = None;
        }
    }

    fn screenshot_step(&mut self, ctx: &egui::Context) {
        let Some(path) = self.screenshot.clone() else { return };
        self.frames += 1;
        ctx.send_viewport_cmd(egui::ViewportCommand::RequestPaintWhileHidden);
        ctx.request_repaint();
        if self.frames >= 120 && !self.shot_requested && self.busy.is_none() && !self.pending_read {
            self.shot_requested = true;
            ctx.request_screenshot(move |img| {
                let [w, h] = img.resolution();
                let mut bytes = Vec::with_capacity(w * h * 4);
                for p in img.pixels() {
                    bytes.extend_from_slice(&[p.r(), p.g(), p.b(), 255]);
                }
                if let Some(parent) = path.parent() {
                    let _ = std::fs::create_dir_all(parent);
                }
                let code = match image::save_buffer(&path, &bytes, w as u32, h as u32, image::ColorType::Rgba8) {
                    Ok(()) => 0,
                    Err(e) => {
                        eprintln!("could not save screenshot: {e}");
                        1
                    }
                };
                std::process::exit(code);
            });
        }
    }
}

fn form_to_model(f: &ModelForm) -> Result<Model, String> {
    let name = f.name.trim().to_string();
    if name.is_empty() {
        return Err("Give the model a name.".into());
    }
    let rk = models::parse_list(&f.read_key)?;
    if rk.len() != 2 || rk.iter().any(|v| *v > 255) {
        return Err("The read key must be two numbers from 0 to 255.".into());
    }
    let wk = f.write_key.trim().to_string();
    if !wk.is_empty() && (wk.len() != 8 || !wk.is_ascii()) {
        return Err("The write key must be exactly 8 letters (or empty).".into());
    }
    let main_addrs = models::parse_list(&f.main_addrs)?;
    if main_addrs.is_empty() {
        return Err("Enter the main pad cells.".into());
    }
    let main_div: f64 = f.main_div.trim().parse().map_err(|_| "The main divider must be a number.".to_string())?;
    let border = if f.border_addrs.trim().is_empty() {
        None
    } else {
        let d: f64 = f.border_div.trim().parse().map_err(|_| "The borderless divider must be a number.".to_string())?;
        Some(models::Counter { addrs: models::parse_list(&f.border_addrs)?, divider: d })
    };
    let reset = models::parse_pairs(&f.reset)?;
    if !wk.is_empty() && reset.is_empty() {
        return Err("Enter the reset values, or leave the write key empty.".into());
    }
    Ok(Model {
        name,
        aliases: vec![],
        read_key: [rk[0] as u8, rk[1] as u8],
        write_key: wk,
        main_waste: models::Counter { addrs: main_addrs, divider: main_div },
        borderless_waste: border,
        third_waste: None,
        reset,
        commit_masks: vec![],
        evidence: Evidence::Mine,
        note: "Codes you entered yourself.".into(),
        percent_estimated: false,
        priority: false,
        custom: true,
    })
}

fn apply_style(ctx: &egui::Context) {
    ctx.set_theme(egui::Theme::Dark);
    ctx.global_style_mut(|s| {
        let v = &mut s.visuals;
        v.panel_fill = BG;
        v.window_fill = PANEL;
        v.extreme_bg_color = Color32::from_rgb(0x10, 0x13, 0x1b);
        v.override_text_color = Some(TEXT);
        v.selection.bg_fill = Color32::from_rgb(0x1f, 0x5a, 0x54);
        v.widgets.inactive.weak_bg_fill = CARD;
        v.widgets.inactive.bg_fill = CARD;
        v.widgets.hovered.weak_bg_fill = LINE;
        v.window_corner_radius = CornerRadius::same(12);
        s.spacing.button_padding = egui::vec2(12.0, 6.0);
    });
}

fn main() -> eframe::Result<()> {
    let args: Vec<String> = std::env::args().collect();
    let screenshot = args.iter().position(|a| a == "--screenshot").and_then(|i| args.get(i + 1)).map(PathBuf::from);

    let mut viewport = egui::ViewportBuilder::default()
        .with_title(APP_TITLE)
        .with_inner_size([1080.0, 780.0])
        .with_min_inner_size([860.0, 580.0]);
    #[allow(unused_mut)]
    let mut options = eframe::NativeOptions::default();
    if screenshot.is_some() {
        viewport = viewport.with_active(false);
        #[cfg(windows)]
        {
            viewport = viewport.with_window_level(egui::WindowLevel::AlwaysOnBottom);
        }
        #[cfg(target_os = "macos")]
        {
            options.event_loop_builder = Some(Box::new(|b| {
                use winit::platform::macos::EventLoopBuilderExtMacOS;
                b.with_activate_ignoring_other_apps(false);
            }));
        }
    }
    options.viewport = viewport;
    eframe::run_native(APP_TITLE, options, Box::new(move |_cc| Ok(Box::new(App::new(screenshot)))))
}
