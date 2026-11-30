use std::path::{Path, PathBuf};
use std::sync::mpsc::{self, Receiver};
use std::thread;
use std::time::{Duration, Instant};

use eframe::egui::{self, Color32, RichText, ScrollArea, TextEdit};
use serde_json::{Value, json};

use crate::clock::{self, Local};
use crate::{config, finance, google, heartbeat, jobs, pc, vault};

#[derive(PartialEq, Clone, Copy)]
pub enum Tab {
    Chat,
    Notices,
    Calendar,
    Reminders,
    Deadlines,
    Finance,
    Jobs,
    Workspace,
    Apps,
    Usage,
    Settings,
}

pub const TABS: [(Tab, &str); 11] = [
    (Tab::Chat, "Chat"),
    (Tab::Notices, "Notices"),
    (Tab::Calendar, "Calendar"),
    (Tab::Reminders, "Reminders"),
    (Tab::Deadlines, "Deadlines"),
    (Tab::Finance, "Finance"),
    (Tab::Jobs, "Jobs"),
    (Tab::Workspace, "Workspace"),
    (Tab::Apps, "Apps"),
    (Tab::Usage, "Usage"),
    (Tab::Settings, "Settings"),
];

const URGENT: Color32 = Color32::from_rgb(230, 120, 120);
const MUTED: Color32 = Color32::from_rgb(150, 150, 165);

// Runs slow work (network, LLM) off the UI thread and hands back the latest result.
struct Fetch<T> {
    rx: Option<Receiver<T>>,
    value: Option<T>,
}

impl<T: Send + 'static> Fetch<T> {
    fn new() -> Self {
        Fetch {
            rx: None,
            value: None,
        }
    }

    fn load(&mut self, ctx: &egui::Context, work: impl FnOnce() -> T + Send + 'static) {
        let (tx, rx) = mpsc::channel();
        let ctx = ctx.clone();
        thread::spawn(move || {
            let _ = tx.send(work());
            ctx.request_repaint();
        });
        self.rx = Some(rx);
    }

    fn get(&mut self) -> Option<&T> {
        if let Some(value) = self.rx.as_ref().and_then(|rx| rx.try_recv().ok()) {
            self.value = Some(value);
            self.rx = None;
        }
        self.value.as_ref()
    }

    fn busy(&self) -> bool {
        self.rx.is_some()
    }
}

pub struct Panels {
    pub tab: Tab,
    opened: Option<Tab>,
    month: (i64, i64),
    calendar: Fetch<Result<Vec<google::Event>, String>>,
    month_reminders: Fetch<Result<Vec<google::Reminder>, String>>,
    reminders: Fetch<Result<Vec<google::Reminder>, String>>,
    action: Fetch<String>,
    weather: Fetch<Option<String>>,
    weather_at: Option<Instant>,
    new_reminder: (String, String),
    money: (String, String, String, bool),
    viewing: Option<(String, String)>,
    settings: Option<Value>,
}

impl Panels {
    pub fn new() -> Panels {
        let today = Local::now().today();
        let month = (
            today[..4].parse().unwrap_or(2026),
            today[5..7].parse().unwrap_or(1),
        );
        Panels {
            tab: Tab::Chat,
            opened: None,
            month,
            calendar: Fetch::new(),
            month_reminders: Fetch::new(),
            reminders: Fetch::new(),
            action: Fetch::new(),
            weather: Fetch::new(),
            weather_at: None,
            new_reminder: (String::new(), today),
            money: (String::new(), String::new(), String::new(), false),
            viewing: None,
            settings: None,
        }
    }

    pub fn tab_bar(&mut self, ui: &mut egui::Ui) {
        ui.horizontal_wrapped(|ui| {
            for (tab, label) in TABS {
                if ui.selectable_label(self.tab == tab, label).clicked() {
                    self.tab = tab;
                }
            }
        });
    }

    // One-line weather for the chat header (Python's wttr.in widget); refreshed every 30 minutes.
    pub fn weather_line(&mut self, ui: &mut egui::Ui) {
        let city = config::load()["city"].as_str().unwrap_or("").to_string();
        if city.is_empty() {
            return;
        }
        if self
            .weather_at
            .is_none_or(|t| t.elapsed() > Duration::from_secs(1800))
        {
            self.weather_at = Some(Instant::now());
            self.weather.load(ui.ctx(), move || weather(&city));
        }
        if let Some(Some(line)) = self.weather.get() {
            ui.label(RichText::new(line.as_str()).color(MUTED));
        }
    }

    pub fn show(&mut self, ui: &mut egui::Ui) {
        let first_frame = self.opened != Some(self.tab);
        self.opened = Some(self.tab);
        if let Some(message) = self.action.get() {
            ui.label(RichText::new(message.as_str()).color(MUTED));
        }
        ScrollArea::vertical()
            .auto_shrink(false)
            .show(ui, |ui| match self.tab {
                Tab::Chat => {}
                Tab::Notices => self.notices(ui),
                Tab::Calendar => self.calendar(ui, first_frame),
                Tab::Reminders => self.reminders(ui, first_frame),
                Tab::Deadlines => self.deadlines(ui),
                Tab::Finance => self.finance(ui),
                Tab::Jobs => self.jobs(ui),
                Tab::Workspace => self.workspace(ui),
                Tab::Apps => apps(ui),
                Tab::Usage => usage(ui),
                Tab::Settings => self.settings(ui, first_frame),
            });
    }

    fn notices(&mut self, ui: &mut egui::Ui) {
        let path = heartbeat::notices_path();
        let mut notices: Vec<Value> = std::fs::read_to_string(&path)
            .unwrap_or_default()
            .lines()
            .filter_map(|l| serde_json::from_str(l).ok())
            .collect();
        ui.horizontal(|ui| {
            ui.heading(format!("Notices ({})", notices.len()));
            if ui.button("Clear all").clicked() {
                let _ = std::fs::write(&path, "");
            }
            if ui.button("Mark all read").clicked() {
                for n in &mut notices {
                    n["read"] = true.into();
                }
                write_jsonl(&path, &notices);
            }
        });
        let mut dismiss = None;
        for notice in notices.iter().rev().take(50) {
            ui.separator();
            let urgent = notice["level"] == "URGENT";
            let unread = !notice["read"].as_bool().unwrap_or(false);
            let ts = notice["ts"].as_str().unwrap_or("");
            ui.horizontal(|ui| {
                let stamp = format!(
                    "{} {}",
                    ts.get(5..10).unwrap_or(""),
                    ts.get(11..16).unwrap_or("")
                );
                ui.label(RichText::new(stamp).color(MUTED));
                let text = RichText::new(notice["text"].as_str().unwrap_or(""));
                ui.label(if urgent {
                    text.color(URGENT)
                } else if unread {
                    text.strong()
                } else {
                    text
                });
                if ui.small_button("✕").clicked() {
                    dismiss = notice["id"].as_str().map(str::to_string);
                }
            });
        }
        if let Some(id) = dismiss {
            notices.retain(|n| n["id"] != id.as_str());
            write_jsonl(&path, &notices);
        }
    }

    fn calendar(&mut self, ui: &mut egui::Ui, first_frame: bool) {
        let (year, month) = self.month;
        let first = format!("{year:04}-{month:02}-01");
        let (next_y, next_m) = if month == 12 {
            (year + 1, 1)
        } else {
            (year, month + 1)
        };
        let next = format!("{next_y:04}-{next_m:02}-01");
        let mut moved = false;
        ui.horizontal(|ui| {
            if ui.button("◀").clicked() {
                self.month = if month == 1 {
                    (year - 1, 12)
                } else {
                    (year, month - 1)
                };
                moved = true;
            }
            ui.heading(format!("{} {year}", MONTH_NAMES[(month - 1) as usize]));
            if ui.button("▶").clicked() {
                self.month = (next_y, next_m);
                moved = true;
            }
        });
        if moved {
            return;
        }
        if first_frame {
            let (from, to) = (first.clone(), next.clone());
            self.calendar
                .load(ui.ctx(), move || google::events_between(&from, &to));
            self.month_reminders
                .load(ui.ctx(), || google::reminders(62));
        }
        let events: Vec<(String, String)> = match self.calendar.get() {
            Some(Ok(events)) => events
                .iter()
                .map(|e| {
                    (
                        e.start.get(..10).unwrap_or("").to_string(),
                        e.summary.clone(),
                    )
                })
                .collect(),
            Some(Err(e)) => {
                ui.label(RichText::new(format!("Calendar unavailable: {e}")).color(URGENT));
                Vec::new()
            }
            None => Vec::new(),
        };
        let reminders: Vec<(String, String)> = match self.month_reminders.get() {
            Some(Ok(list)) => list
                .iter()
                .map(|r| (r.due.clone(), format!("⏰ {}", r.title)))
                .collect(),
            _ => Vec::new(),
        };
        let days = clock::days_between(&first, &next).unwrap_or(30);
        // 1970-01-01 was a Thursday, so +4 makes Sunday = 0.
        let lead = (clock::days_between("1970-01-01", &first).unwrap_or(0) + 4).rem_euclid(7);
        let today = Local::now().today();
        egui::Grid::new("month")
            .num_columns(7)
            .min_col_width(52.0)
            .striped(true)
            .show(ui, |ui| {
                for name in ["Sun", "Mon", "Tue", "Wed", "Thu", "Fri", "Sat"] {
                    ui.label(RichText::new(name).color(MUTED));
                }
                ui.end_row();
                for cell in 0..(lead + days + 6) / 7 * 7 {
                    let day = cell - lead + 1;
                    if (1..=days).contains(&day) {
                        let date = format!("{year:04}-{month:02}-{day:02}");
                        ui.vertical(|ui| {
                            let number = RichText::new(day.to_string()).strong();
                            ui.label(if date == today {
                                number.color(Color32::from_rgb(140, 110, 255))
                            } else {
                                number
                            });
                            for (_, title) in events
                                .iter()
                                .chain(&reminders)
                                .filter(|(d, _)| *d == date)
                                .take(3)
                            {
                                ui.label(RichText::new(title.as_str()).small());
                            }
                        });
                    } else {
                        ui.label("");
                    }
                    if cell % 7 == 6 {
                        ui.end_row();
                    }
                }
            });
    }

    fn reminders(&mut self, ui: &mut egui::Ui, first_frame: bool) {
        if first_frame {
            self.reminders.load(ui.ctx(), || google::reminders(30));
        }
        ui.heading("Reminders (next 30 days)");
        ui.horizontal(|ui| {
            ui.add(
                TextEdit::singleline(&mut self.new_reminder.0)
                    .hint_text("Reminder")
                    .desired_width(180.0),
            );
            ui.add(TextEdit::singleline(&mut self.new_reminder.1).desired_width(90.0));
            if ui.button("Add").clicked() && !self.new_reminder.0.trim().is_empty() {
                let (title, date) = (
                    self.new_reminder.0.trim().to_string(),
                    self.new_reminder.1.trim().to_string(),
                );
                self.new_reminder.0.clear();
                self.action
                    .load(ui.ctx(), move || google::create_reminder(&title, &date, ""));
                self.opened = None;
            }
        });
        let mut done = None;
        let busy = self.reminders.busy();
        match self.reminders.get() {
            Some(Ok(list)) if list.is_empty() => {
                ui.label("Nothing due.");
            }
            Some(Ok(list)) => {
                for r in list {
                    ui.horizontal(|ui| {
                        ui.label(RichText::new(&r.due).color(MUTED));
                        ui.label(&r.title);
                        if ui.small_button("Done").clicked() {
                            done = Some(r.title.clone());
                        }
                    });
                }
            }
            Some(Err(e)) => {
                ui.label(RichText::new(e.as_str()).color(URGENT));
            }
            None if busy => {
                ui.spinner();
            }
            None => {}
        }
        if let Some(title) = done {
            self.action
                .load(ui.ctx(), move || google::complete_reminder(&title));
            self.opened = None;
        }
    }

    fn deadlines(&mut self, ui: &mut egui::Ui) {
        let conf = config::load();
        let Some(vault) = config::vault_dir(&conf) else {
            ui.label("No vault configured.");
            return;
        };
        let today = Local::now().today();
        let md = std::fs::read_to_string(vault.join("DEADLINES.md")).unwrap_or_default();
        let items = heartbeat::scan_deadlines(&md, &today);
        ui.heading(format!("Deadlines ({})", items.len()));
        let mut done = None;
        for d in &items {
            ui.horizontal(|ui| {
                let when = match d.days {
                    n if n < 0 => format!("{} days overdue", -n),
                    0 => "today".into(),
                    1 => "tomorrow".into(),
                    n => format!("in {n} days"),
                };
                let label = RichText::new(when);
                ui.label(if d.days <= 1 {
                    label.color(URGENT)
                } else {
                    label.color(MUTED)
                });
                ui.label(if d.course.is_empty() {
                    d.title.clone()
                } else {
                    format!("{} — {}", d.course, d.title)
                });
                if ui.small_button("Done").clicked() {
                    done = Some(d.title.clone());
                }
            });
        }
        if let Some(title) = done {
            let message = vault::complete_deadline(&vault, &title, &today);
            self.action.load(ui.ctx(), move || message);
        }
    }

    fn finance(&mut self, ui: &mut egui::Ui) {
        let conf = config::load();
        let Some(vault) = config::vault_dir(&conf) else {
            ui.label("No vault configured.");
            return;
        };
        let clock = Local::now();
        let today = clock.today();
        let month = &today[..7];
        let text =
            std::fs::read_to_string(vault.join(format!("finance/{month}.md"))).unwrap_or_default();
        ui.heading(format!("Finance — {month}"));
        let summary = text
            .split("## Summary")
            .nth(1)
            .and_then(|s| s.split("\n## ").next())
            .unwrap_or("_(no entries yet)_");
        ui.label(RichText::new(summary.trim()).monospace());
        ui.separator();
        ui.horizontal(|ui| {
            ui.add(
                TextEdit::singleline(&mut self.money.0)
                    .hint_text("Amount")
                    .desired_width(70.0),
            );
            ui.add(
                TextEdit::singleline(&mut self.money.1)
                    .hint_text("category")
                    .desired_width(90.0),
            );
            ui.add(
                TextEdit::singleline(&mut self.money.2)
                    .hint_text("note")
                    .desired_width(120.0),
            );
            ui.checkbox(&mut self.money.3, "income");
            if ui.button("Log").clicked()
                && let Ok(amount) = self.money.0.trim().parse::<f64>()
            {
                let kind = if self.money.3 { "income" } else { "expense" };
                let t = clock::iso(clock.local());
                let stamp = finance::Stamp {
                    year: t[..4].parse().unwrap_or(0),
                    month: t[5..7].parse().unwrap_or(0),
                    day: t[8..10].parse().unwrap_or(0),
                    hour: t[11..13].parse().unwrap_or(0),
                    minute: t[14..16].parse().unwrap_or(0),
                };
                let category = self
                    .money
                    .1
                    .split_whitespace()
                    .next()
                    .unwrap_or("misc")
                    .to_string();
                let message =
                    finance::log(&vault, amount, &category, self.money.2.trim(), kind, &stamp)
                        .unwrap_or_else(|e| e);
                self.money = (String::new(), String::new(), String::new(), false);
                self.action.load(ui.ctx(), move || message);
            }
        });
    }

    fn jobs(&mut self, ui: &mut egui::Ui) {
        let path = jobs::jobs_path();
        let mut rows = jobs::load_jobs(&path);
        let open: Vec<usize> = (0..rows.len())
            .filter(|&i| rows[i]["status"] != "dismissed")
            .collect();
        ui.heading(format!("Jobs ({} open)", open.len()));
        let mut change: Option<(usize, &str)> = None;
        let mut draft = None;
        for &i in open.iter().rev() {
            let row = &rows[i];
            ui.separator();
            ui.label(RichText::new(row["title"].as_str().unwrap_or("")).strong());
            let place = [
                row["company"].as_str(),
                row["location"].as_str(),
                row["remote"].as_str(),
            ]
            .into_iter()
            .flatten()
            .filter(|s| !s.is_empty())
            .collect::<Vec<_>>()
            .join(" · ");
            ui.label(
                RichText::new(format!(
                    "{place}  [{}]",
                    row["status"].as_str().unwrap_or("new")
                ))
                .color(MUTED),
            );
            ui.horizontal(|ui| {
                if ui.small_button("Open").clicked()
                    && let Some(link) = row["link"].as_str().filter(|l| l.starts_with("https://"))
                {
                    let _ = std::process::Command::new("explorer").arg(link).spawn();
                }
                if ui.small_button("Draft application").clicked() {
                    draft = Some(i);
                }
                if ui.small_button("Applied").clicked() {
                    change = Some((i, "applied"));
                }
                if ui.small_button("Dismiss").clicked() {
                    change = Some((i, "dismissed"));
                }
            });
        }
        if let Some((i, status)) = change {
            rows[i]["status"] = status.into();
            jobs::save_jobs(&path, &rows);
        }
        if let Some(i) = draft {
            let job = rows[i].clone();
            self.action.load(ui.ctx(), move || draft_application(&job));
        }
    }

    fn workspace(&mut self, ui: &mut egui::Ui) {
        let Some(vault) = config::vault_dir(&config::load()) else {
            ui.label("No vault configured.");
            return;
        };
        if let Some((name, text)) = &self.viewing {
            let close = ui.horizontal(|ui| {
                ui.heading(name.as_str());
                ui.button("Back").clicked()
            });
            ui.label(RichText::new(text.as_str()).monospace());
            if close.inner {
                self.viewing = None;
            }
            return;
        }
        for (title, dir) in [
            ("Drafts", vault.join("drafts/active")),
            ("Scratch", vault.join("scratch")),
        ] {
            ui.heading(title);
            let mut files: Vec<PathBuf> = walk(&dir);
            files.sort();
            if files.is_empty() {
                ui.label(RichText::new("(empty)").color(MUTED));
            }
            for file in files {
                let name = file
                    .strip_prefix(&dir)
                    .unwrap_or(&file)
                    .display()
                    .to_string();
                if ui.link(&name).clicked() {
                    self.viewing = Some((name, std::fs::read_to_string(&file).unwrap_or_default()));
                }
            }
            ui.add_space(8.0);
        }
    }

    fn settings(&mut self, ui: &mut egui::Ui, first_frame: bool) {
        if first_frame || self.settings.is_none() {
            self.settings = Some(config::load());
        }
        let Some(conf) = self.settings.as_mut() else {
            return;
        };
        ui.heading("Settings");
        egui::Grid::new("settings").num_columns(2).show(ui, |ui| {
            for (key, label) in [
                ("vault_path", "Vault folder"),
                ("ptt_key", "Push-to-talk key"),
                ("quiet_hours_start", "Quiet hours start"),
                ("quiet_hours_end", "Quiet hours end"),
                ("briefing_time", "Morning briefing"),
                ("wrap_time", "Evening wrap"),
                ("city", "Weather city"),
            ] {
                ui.label(label);
                let mut value = conf[key].as_str().unwrap_or("").to_string();
                if ui
                    .add(TextEdit::singleline(&mut value).desired_width(140.0))
                    .changed()
                {
                    conf[key] = value.into();
                }
                ui.end_row();
            }
            ui.label("Voice");
            let current = conf["tts_kokoro_voice"]
                .as_str()
                .unwrap_or("bf_isabella")
                .to_string();
            egui::ComboBox::from_id_salt("voice")
                .selected_text(&current)
                .show_ui(ui, |ui| {
                    for voice in kokoro_voices() {
                        if ui.selectable_label(voice == current, &voice).clicked() {
                            conf["tts_kokoro_voice"] = voice.into();
                        }
                    }
                });
            ui.end_row();
            ui.label("Duck other apps to %");
            let mut percent = conf["audio_duck_percent"].as_f64().unwrap_or(25.0);
            if ui
                .add(egui::Slider::new(&mut percent, 0.0..=100.0))
                .changed()
            {
                conf["audio_duck_percent"] = json!(percent.round());
            }
            ui.end_row();
        });
        for (key, label) in [
            ("audio_duck_enabled", "Lower other apps while Vesper talks"),
            ("clap_enabled", "Double clap interrupts Vesper"),
            (
                "activity_awareness_enabled",
                "Stay quiet while games are running",
            ),
            ("idle_return_enabled", "Welcome back after time away"),
            ("briefing_enabled", "Morning briefing and evening wrap"),
            ("job_alerts_enabled", "Collect job alerts from email"),
            (
                "university_intake_enabled",
                "Import coursework into the vault",
            ),
        ] {
            let mut on = conf[key].as_bool().unwrap_or(false);
            if ui.checkbox(&mut on, label).changed() {
                conf[key] = on.into();
            }
        }
        ui.horizontal(|ui| {
            if ui.button("Save").clicked() {
                let message = save_settings(conf);
                self.action.load(ui.ctx(), move || message);
            }
            ui.label(
                RichText::new("Voice, key and clap changes apply after restarting Vesper.")
                    .color(MUTED),
            );
        });
        ui.separator();
        ui.heading("Google");
        for account in google::accounts() {
            let label = account.clone().unwrap_or_else(|| "primary".into());
            if ui.button(format!("Reconnect {label}")).clicked() {
                self.action.load(ui.ctx(), move || {
                    google::reconnect(account.as_deref()).unwrap_or_else(|e| e)
                });
            }
        }
        ui.separator();
        ui.heading("Heartbeat");
        let state = std::fs::read_to_string(crate::data_dir().join("heartbeat_state.json"))
            .ok()
            .and_then(|s| serde_json::from_str::<Value>(&s).ok())
            .unwrap_or_default();
        for (key, label) in [
            ("briefing_date", "Morning briefing last ran"),
            ("wrap_date", "Evening wrap last ran"),
            ("git_todo_date", "Daily summary last ran"),
            ("build_watch_date", "Build watch last ran"),
            ("vault_rollup_date", "Vault rollup last ran"),
        ] {
            ui.label(format!(
                "{label}: {}",
                state[key].as_str().unwrap_or("never")
            ));
        }
    }
}

const MONTH_NAMES: [&str; 12] = [
    "January",
    "February",
    "March",
    "April",
    "May",
    "June",
    "July",
    "August",
    "September",
    "October",
    "November",
    "December",
];

fn write_jsonl(path: &Path, rows: &[Value]) {
    let text: String = rows.iter().map(|r| format!("{r}\n")).collect();
    let _ = std::fs::write(path, text);
}

fn walk(dir: &Path) -> Vec<PathBuf> {
    let mut out = Vec::new();
    for entry in std::fs::read_dir(dir).into_iter().flatten().flatten() {
        let path = entry.path();
        if path.is_dir() {
            out.extend(walk(&path));
        } else {
            out.push(path);
        }
    }
    out
}

fn apps(ui: &mut egui::Ui) {
    let conf = config::load();
    ui.heading("Apps");
    let Some(apps) = conf["pc_control_apps"]
        .as_object()
        .filter(|a| !a.is_empty())
    else {
        ui.label("No apps configured (pc_control_apps in config.json).");
        return;
    };
    let mut names: Vec<&String> = apps.keys().collect();
    names.sort();
    for name in names {
        if ui.button(format!("Launch {name}")).clicked() {
            pc::launch_app(&conf, name);
        }
    }
}

fn usage(ui: &mut egui::Ui) {
    let today = Local::now().today();
    let week_start = clock::add_days(&today, -6).unwrap_or_default();
    let (mut day_cost, mut day_turns, mut week_cost, mut day_in, mut day_out) = (0.0, 0, 0.0, 0, 0);
    for row in std::fs::read_to_string(crate::data_dir().join("usage.jsonl"))
        .unwrap_or_default()
        .lines()
        .filter_map(|l| serde_json::from_str::<Value>(l).ok())
    {
        let day = row["ts"]
            .as_str()
            .unwrap_or("")
            .get(..10)
            .unwrap_or("")
            .to_string();
        let cost = row["cost"].as_f64().unwrap_or(0.0);
        if day >= week_start {
            week_cost += cost;
        }
        if day == today {
            day_cost += cost;
            day_turns += 1;
            day_in += row["in"].as_u64().unwrap_or(0);
            day_out += row["out"].as_u64().unwrap_or(0);
        }
    }
    ui.heading("Usage");
    ui.label(format!(
        "Today: {day_turns} turns, {day_in} tokens in, {day_out} out, ${day_cost:.2}"
    ));
    ui.label(format!("Last 7 days: ${week_cost:.2}"));
    ui.label(
        RichText::new(
            "Max-plan turns are included in your subscription; cost is Claude's estimate.",
        )
        .color(MUTED),
    );
}

fn kokoro_voices() -> Vec<String> {
    let mut voices: Vec<String> = std::fs::read_dir(crate::data_dir().join("models/kokoro/voices"))
        .into_iter()
        .flatten()
        .flatten()
        .filter_map(|e| {
            e.path()
                .file_stem()
                .map(|s| s.to_string_lossy().into_owned())
        })
        .collect();
    voices.sort();
    voices
}

// Writes only the keys the user changed into %APPDATA%\Vesper\config.json; everything else is kept.
fn save_settings(edited: &Value) -> String {
    let path = crate::data_dir().join("config.json");
    let mut user: Value = match std::fs::read_to_string(&path) {
        Ok(text) => match serde_json::from_str(&text) {
            Ok(value) => value,
            Err(e) => {
                return format!(
                    "config.json is unreadable ({e}); fix it before saving — nothing was changed."
                );
            }
        },
        Err(_) => json!({}),
    };
    let defaults = config::load();
    for key in [
        "vault_path",
        "ptt_key",
        "quiet_hours_start",
        "quiet_hours_end",
        "briefing_time",
        "wrap_time",
        "city",
        "tts_kokoro_voice",
        "audio_duck_percent",
        "audio_duck_enabled",
        "clap_enabled",
        "activity_awareness_enabled",
        "idle_return_enabled",
        "briefing_enabled",
        "job_alerts_enabled",
        "university_intake_enabled",
    ] {
        let value = &edited[key];
        let blank = value.is_null() || value.as_str() == Some("");
        if !blank && (user.get(key).is_some() || *value != defaults[key]) {
            user[key] = value.clone();
        }
    }
    match serde_json::to_string_pretty(&user) {
        Ok(text) => match std::fs::write(path.with_extension("json.tmp"), text)
            .and_then(|()| std::fs::rename(path.with_extension("json.tmp"), &path))
        {
            Ok(()) => "Settings saved.".into(),
            Err(e) => format!("Couldn't save settings: {e}"),
        },
        Err(e) => e.to_string(),
    }
}

fn weather(city: &str) -> Option<String> {
    let url = format!("https://wttr.in/{}?format=j1", city.replace(' ', "+"));
    let data: Value = ureq::get(&url).call().ok()?.body_mut().read_json().ok()?;
    let now = &data["current_condition"][0];
    let temp = now["temp_C"].as_str()?;
    let desc = now["weatherDesc"][0]["value"].as_str().unwrap_or("").trim();
    Some(format!("{city} {temp}°C, {desc}"))
}

// Python Vesper's jobs.draft_application: a tailored email from the resume note, saved as a draft.
const DRAFT_SYSTEM: &str = "You write tailored job-application emails. Use only facts from the candidate's resume \
note — never invent experience, employers, dates, or qualifications. Output only the email: a Subject: line, a \
greeting, 2-3 short paragraphs matching the resume to the posting, and a sign-off. No commentary, no placeholders. \
Write like a person, not a language model: no em-dashes, no stock filler phrases (\"I hope this finds you well\", \
\"I'm excited to\", \"furthermore\"), no rhetorical X-Y-and-Z triplets.";

fn slug(text: &str) -> String {
    let dashed: String = text
        .to_lowercase()
        .chars()
        .map(|c| if c.is_ascii_alphanumeric() { c } else { '-' })
        .collect();
    let joined = dashed
        .split('-')
        .filter(|s| !s.is_empty())
        .collect::<Vec<_>>()
        .join("-");
    if joined.is_empty() {
        "job".into()
    } else {
        joined
    }
}

fn draft_application(job: &Value) -> String {
    let Some(vault) = config::vault_dir(&config::load()) else {
        return "No vault configured.".into();
    };
    let resume = std::fs::read_to_string(vault.join("profile/RESUME.md")).unwrap_or_default();
    if resume.trim().is_empty() {
        return "profile/RESUME.md is missing or empty — fill it in before drafting".into();
    }
    let field = |k: &str| job[k].as_str().unwrap_or("").to_string();
    let remote = if field("remote").is_empty() {
        "unstated".into()
    } else {
        field("remote")
    };
    let prompt = format!(
        "Job posting:\n  Title: {}\n  Company: {}\n  Location: {}\n  Remote: {remote}\n  Link: {}\n\nCandidate resume note:\n{}\n\nWrite the application email for this posting.",
        field("title"),
        field("company"),
        field("location"),
        field("link"),
        resume.trim()
    );
    let text = match crate::brain::one_shot(DRAFT_SYSTEM, &prompt, "sonnet") {
        Ok(text) if !text.is_empty() => text,
        Ok(_) => return "The brain returned no draft.".into(),
        Err(e) => return format!("Draft failed: {e}"),
    };
    let name = format!("{}-{}.md", slug(&field("company")), slug(&field("title")));
    let result = vault::write_workspace(&vault, &format!("drafts/active/{name}"), &text);
    if result.starts_with("Wrote") {
        let path = jobs::jobs_path();
        let mut rows = jobs::load_jobs(&path);
        for row in rows.iter_mut().filter(|r| r["id"] == job["id"]) {
            row["status"] = "drafted".into();
        }
        jobs::save_jobs(&path, &rows);
    }
    result
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn slugs_for_draft_names() {
        assert_eq!(slug("Acme Corp."), "acme-corp");
        assert_eq!(
            slug("Senior Rust Engineer (Remote)"),
            "senior-rust-engineer-remote"
        );
        assert_eq!(slug("!!!"), "job");
    }
}
