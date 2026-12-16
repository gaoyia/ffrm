use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicI8, AtomicU8, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

use gpui::{
    canvas, div, ease_in_out, fill, hsla, linear_color_stop, linear_gradient, point, prelude::*,
    px, rgb, size, svg, Animation, AnimationExt, App, Application, AssetSource, Bounds,
    ClipboardItem, Context, ExternalPaths, FocusHandle, FontWeight, HighlightStyle, IntoElement,
    KeyDownEvent, MouseButton, MouseDownEvent, MouseMoveEvent, ScrollHandle, SharedString,
    StyledText, TextLayout, Window, WindowBounds, WindowControlArea, WindowOptions,
};

use ffrm::Inspection;

use crate::config::{self, Config, Lang};
use crate::desktop_delete::{delete_one, DeleteFailure};
use crate::menu::{self, MenuState};
use crate::platform;
use crate::update::{self, InstallStep, Status};

const CANVAS: u32 = 0x12110f;
const INK: u32 = 0x1c1a17;
const LINE: u32 = 0x3c362e;
const CREAM: u32 = 0xf4efe6;
const STONE: u32 = 0xa89b8c;
const BRASS: u32 = 0xc6a57a;
const DELETE: u32 = 0xb5523e;
const DELETE_PRESSED: u32 = 0x8c3f2e;
const PRESSED: u32 = 0x2a261f;
const LIST_RADIUS: f32 = 24.;

fn text(lang: Lang, zh: &'static str, en: &'static str) -> &'static str {
    match lang {
        Lang::Zh => zh,
        Lang::En => en,
    }
}

fn window_title(lang: Lang) -> &'static str {
    text(lang, "文件强制解锁删除工具", "Force Unlock and Delete")
}

fn menu_label(lang: Lang) -> &'static str {
    text(lang, "强制解锁删除", "Force Unlock and Delete")
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Page {
    Queue,
    Settings,
}

#[derive(PartialEq, Eq)]
enum UpdateState {
    Checking,
    Current,
    Available(String),
    Downloading(Option<u8>),
    Installing,
    Missing,
    Failed,
    UpdateFailed,
}

impl From<Status> for UpdateState {
    fn from(status: Status) -> Self {
        match status {
            Status::Current => UpdateState::Current,
            Status::Available(version) => UpdateState::Available(version),
            Status::Missing => UpdateState::Missing,
            Status::Failed => UpdateState::Failed,
        }
    }
}

struct Note {
    ok: bool,
    text: String,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Job {
    Refresh,
    Unlock,
    Delete,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Mark {
    Checking,
    Free,
    Locked,
    Critical,
    Unlisted,
    Error,
}

#[derive(Clone)]
struct Failure {
    path: PathBuf,
    reason: String,
    unlock: bool,
    access_denied: bool,
    retry_admin: bool,
    suggest_unlock: bool,
}

struct Item {
    path: PathBuf,
    mark: Mark,
}

pub struct Desktop {
    items: Vec<Item>,
    busy: bool,
    job: Option<Job>,
    pending_refresh: bool,
    unlock: bool,
    force: bool,
    admin_delete: bool,
    admin_running: bool,
    admin_cancelled: bool,
    pinned: bool,
    lang: Lang,
    lang_anim: usize,
    failures: Vec<Failure>,
    scroll: ScrollHandle,
    scroll_grab: Option<gpui::Pixels>,
    page: Page,
    config_error: Option<String>,
    menu_state: MenuState,
    menu_note: Option<Note>,
    update_epoch: u64,
    update_checked: bool,
    update: UpdateState,
    config_focus: FocusHandle,
    config_anchor: Option<usize>,
    config_head: Option<usize>,
    config_dragging: bool,
}

impl Desktop {
    fn from_config(
        config: Config,
        config_error: Option<String>,
        config_focus: FocusHandle,
    ) -> Self {
        Self {
            items: Vec::new(),
            busy: false,
            job: None,
            pending_refresh: false,
            unlock: config.unlock,
            force: config.force,
            admin_delete: config.admin_delete,
            admin_running: false,
            admin_cancelled: false,
            pinned: config.pinned,
            lang: config.lang,
            lang_anim: 0,
            failures: Vec::new(),
            scroll: ScrollHandle::new(),
            scroll_grab: None,
            page: Page::Queue,
            config_error,
            menu_state: MenuState::Absent,
            menu_note: None,
            update_epoch: 0,
            update_checked: false,
            update: UpdateState::Checking,
            config_focus,
            config_anchor: None,
            config_head: None,
            config_dragging: false,
        }
    }

    fn copy_config_path(&mut self, cx: &mut Context<Self>) {
        let path = config::config_path().display().to_string();
        let selected = self
            .config_anchor
            .zip(self.config_head)
            .and_then(|(anchor, head)| {
                if anchor == head {
                    return None;
                }
                let start = char_index(&path, anchor.min(head));
                let end = char_index(&path, anchor.max(head));
                path.get(start..end)
                    .filter(|text| !text.is_empty())
                    .map(str::to_string)
            });
        cx.write_to_clipboard(ClipboardItem::new_string(selected.unwrap_or(path)));
    }

    fn choose_language(&mut self, lang: Lang, window: &mut Window, cx: &mut Context<Self>) {
        if self.lang == lang {
            return;
        }
        self.lang = lang;
        self.lang_anim = self.lang_anim.wrapping_add(1);
        window.set_window_title(window_title(lang));
        self.persist();
        if menu::state() == MenuState::Current {
            if let Err(error) = menu::install(menu_label(lang), lang) {
                self.menu_note = Some(Note {
                    ok: false,
                    text: error,
                });
                self.menu_state = menu::state();
            }
        }
        if self.items.is_empty() {
            cx.notify();
            return;
        }
        if self.busy {
            self.pending_refresh = true;
            cx.notify();
            return;
        }
        self.run_job(cx, Job::Refresh);
    }

    fn waiting_for_unlock(&self) -> bool {
        match self.job {
            Some(Job::Unlock) => true,
            Some(Job::Delete) => self.unlock && !self.admin_running,
            _ => false,
        }
    }

    fn toggle_pin(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.pinned = !self.pinned;
        platform::set_topmost(window, self.pinned);
        self.persist();
        cx.notify();
    }

    fn toggle_unlock(&mut self, cx: &mut Context<Self>) {
        if self.busy {
            return;
        }
        self.unlock = !self.unlock;
        self.persist();
        cx.notify();
    }

    fn toggle_force(&mut self, cx: &mut Context<Self>) {
        if self.busy {
            return;
        }
        self.force = !self.force;
        self.persist();
        cx.notify();
    }

    #[cfg(windows)]
    fn toggle_admin_delete(&mut self, cx: &mut Context<Self>) {
        if self.busy {
            return;
        }
        self.admin_delete = !self.admin_delete;
        self.persist();
        cx.notify();
    }

    fn toggle_settings(&mut self, cx: &mut Context<Self>) {
        if self.page == Page::Settings {
            self.page = Page::Queue;
        } else {
            self.page = Page::Settings;
            self.menu_state = menu::state();
            self.menu_note = None;
            if !self.update_checked {
                self.update_checked = true;
                self.check_update(cx);
            }
        }
        cx.notify();
    }

    fn check_update(&mut self, cx: &mut Context<Self>) {
        if update_in_progress(&self.update) {
            return;
        }
        self.update_epoch = self.update_epoch.wrapping_add(1);
        let epoch = self.update_epoch;
        self.update = UpdateState::Checking;
        cx.spawn(async move |this, cx| {
            let status = cx
                .background_spawn(async { update::check(env!("CARGO_PKG_VERSION")) })
                .await;
            this.update(cx, |this, cx| {
                if this.update_epoch == epoch && !update_in_progress(&this.update) {
                    this.update = UpdateState::from(status);
                    cx.notify();
                }
            })
            .ok();
        })
        .detach();
    }

    fn install_update(&mut self, cx: &mut Context<Self>) {
        if !matches!(self.update, UpdateState::Available(_)) {
            return;
        }
        self.update = UpdateState::Downloading(Some(0));
        cx.notify();
        let percent = Arc::new(AtomicI8::new(0));
        let phase = Arc::new(AtomicU8::new(0));
        let finished = Arc::new(AtomicBool::new(false));
        let percent_watch = percent.clone();
        let phase_watch = phase.clone();
        let finished_watch = finished.clone();
        cx.spawn(async move |this, cx| {
            let task = cx.background_spawn(async move {
                let result = update::install(|step| match step {
                    InstallStep::Download(value) => {
                        let stored = value.map(|value| value as i8).unwrap_or(-1);
                        percent.store(stored, Ordering::Relaxed);
                        phase.store(0, Ordering::Relaxed);
                    }
                    InstallStep::Replace => phase.store(1, Ordering::Relaxed),
                });
                finished.store(true, Ordering::Release);
                result
            });
            loop {
                let phase = phase_watch.load(Ordering::Relaxed);
                let percent = percent_watch.load(Ordering::Relaxed);
                let done = finished_watch.load(Ordering::Acquire);
                this.update(cx, |this, cx| {
                    let next = if phase == 1 {
                        UpdateState::Installing
                    } else if percent < 0 {
                        UpdateState::Downloading(None)
                    } else {
                        UpdateState::Downloading(Some(percent as u8))
                    };
                    if this.update != next {
                        this.update = next;
                        cx.notify();
                    }
                })
                .ok();
                if done {
                    break;
                }
                cx.background_executor()
                    .timer(Duration::from_millis(80))
                    .await;
            }
            let result = task.await;
            this.update(cx, |this, cx| {
                if result.is_ok() {
                    cx.quit();
                } else if update_in_progress(&this.update) {
                    this.update = UpdateState::UpdateFailed;
                    cx.notify();
                }
            })
            .ok();
        })
        .detach();
    }

    fn install_menu(&mut self, cx: &mut Context<Self>) {
        let lang = self.lang;
        self.menu_note = Some(match menu::install(menu_label(lang), lang) {
            Ok(()) => Note {
                ok: true,
                text: text(lang, "已添加到右键菜单", "Added to the context menu").to_string(),
            },
            Err(error) => Note {
                ok: false,
                text: error,
            },
        });
        self.menu_state = menu::state();
        cx.notify();
    }

    fn remove_menu(&mut self, cx: &mut Context<Self>) {
        let lang = self.lang;
        self.menu_note = Some(match menu::remove(lang) {
            Ok(()) => Note {
                ok: true,
                text: text(lang, "已从右键菜单移除", "Removed from the context menu").to_string(),
            },
            Err(error) => Note {
                ok: false,
                text: error,
            },
        });
        self.menu_state = menu::state();
        cx.notify();
    }

    fn persist(&mut self) {
        let config = Config {
            lang: self.lang,
            unlock: self.unlock,
            force: self.force,
            admin_delete: self.admin_delete,
            pinned: self.pinned,
        };
        self.config_error = config.save().err();
    }

    fn add_paths(&mut self, paths: &[PathBuf], cx: &mut Context<Self>) {
        let mut added = false;
        for path in paths {
            if self.items.iter().any(|item| item.path == *path) {
                continue;
            }
            self.items.push(Item {
                path: path.clone(),
                mark: Mark::Checking,
            });
            added = true;
        }
        if !added {
            return;
        }
        if self.busy {
            self.pending_refresh = true;
            cx.notify();
            return;
        }
        self.run_job(cx, Job::Refresh);
    }

    fn run_job(&mut self, cx: &mut Context<Self>, job: Job) {
        let paths = self.items.iter().map(|item| item.path.clone()).collect();
        self.run_paths(
            cx,
            job,
            paths,
            job == Job::Delete && self.admin_delete_enabled(),
            false,
        );
    }

    fn admin_delete_enabled(&self) -> bool {
        cfg!(windows) && self.admin_delete
    }

    fn retry_admin(&mut self, cx: &mut Context<Self>) {
        let paths = self
            .failures
            .iter()
            .filter(|failure| {
                failure.retry_admin && self.items.iter().any(|item| item.path == failure.path)
            })
            .map(|failure| failure.path.clone())
            .collect();
        self.run_paths(cx, Job::Delete, paths, true, true);
    }

    fn run_paths(
        &mut self,
        cx: &mut Context<Self>,
        job: Job,
        paths: Vec<PathBuf>,
        admin: bool,
        retry: bool,
    ) {
        if self.busy || (paths.is_empty() && job != Job::Refresh) {
            return;
        }
        self.busy = true;
        self.job = Some(job);
        self.admin_running = admin;
        if job != Job::Refresh {
            self.admin_cancelled = false;
        }
        let retry_paths = retry.then(|| paths.clone());
        let force = self.force;
        let unlock = self.unlock;
        let hold_mask = self.waiting_for_unlock();
        let started = Instant::now();
        cx.notify();
        cx.spawn(async move |this, cx| {
            let outcome = cx
                .background_spawn(async move { perform(job, paths, unlock, force, admin) })
                .await;
            if hold_mask {
                let remain = Duration::from_millis(600).saturating_sub(started.elapsed());
                if !remain.is_zero() {
                    gpui::Timer::after(remain).await;
                }
            }
            this.update(cx, |this, cx| {
                this.apply(outcome, retry_paths.as_deref());
                this.busy = false;
                this.job = None;
                this.admin_running = false;
                let refresh = this.pending_refresh;
                this.pending_refresh = false;
                if refresh && !this.items.is_empty() {
                    this.run_job(cx, Job::Refresh);
                } else {
                    cx.notify();
                }
            })
            .ok();
        })
        .detach();
    }

    fn apply(&mut self, outcome: Outcome, retry_paths: Option<&[PathBuf]>) {
        match outcome {
            #[cfg(windows)]
            Outcome::AdminCancelled => self.admin_cancelled = true,
            Outcome::Refreshed(details) => {
                for (path, mark) in details {
                    if let Some(item) = self.items.iter_mut().find(|item| item.path == path) {
                        item.mark = mark;
                    }
                }
            }
            Outcome::Done {
                failures,
                removed,
                details,
            } => {
                self.items
                    .retain(|item| !removed.iter().any(|path| path == &item.path));
                for (path, mark) in details {
                    if let Some(item) = self.items.iter_mut().find(|item| item.path == path) {
                        item.mark = mark;
                    }
                }
                if let Some(paths) = retry_paths {
                    self.failures
                        .retain(|failure| !paths.contains(&failure.path));
                    self.failures.extend(failures);
                } else {
                    self.failures = failures;
                }
            }
        }
    }
}

enum Outcome {
    Refreshed(Vec<(PathBuf, Mark)>),
    #[cfg(windows)]
    AdminCancelled,
    Done {
        failures: Vec<Failure>,
        removed: Vec<PathBuf>,
        details: Vec<(PathBuf, Mark)>,
    },
}

fn perform(job: Job, paths: Vec<PathBuf>, unlock: bool, force: bool, admin: bool) -> Outcome {
    match job {
        Job::Refresh => {
            let details = paths
                .into_iter()
                .map(|path| {
                    let mark = classify_path(&path);
                    (path, mark)
                })
                .collect();
            Outcome::Refreshed(details)
        }
        Job::Unlock => {
            let mut failures = Vec::new();
            for path in &paths {
                if let Err(error) = ffrm::release(path, force) {
                    failures.push(failure(
                        path,
                        DeleteFailure {
                            reason: error,
                            during_unlock: true,
                            access_denied: false,
                        },
                        false,
                        false,
                    ));
                }
            }
            let details = paths
                .iter()
                .map(|path| (path.clone(), classify_path(path)))
                .collect();
            Outcome::Done {
                failures,
                removed: Vec::new(),
                details,
            }
        }
        Job::Delete => {
            #[cfg(windows)]
            {
                let already_admin = crate::elevation::is_admin();
                if admin && !already_admin {
                    return perform_as_admin(paths, unlock, force);
                }
                perform_delete(paths, unlock, force, !already_admin)
            }
            #[cfg(not(windows))]
            {
                let _ = admin;
                perform_delete(paths, unlock, force, false)
            }
        }
    }
}

fn perform_delete(paths: Vec<PathBuf>, unlock: bool, force: bool, can_elevate: bool) -> Outcome {
    let results = paths.into_iter().map(|path| {
        let result = delete_one(&path, unlock, force);
        (path, result)
    });
    finish_delete(results, can_elevate, unlock)
}

#[cfg(windows)]
fn perform_as_admin(paths: Vec<PathBuf>, unlock: bool, force: bool) -> Outcome {
    use crate::elevation::{AdminBatch, AdminError};

    let prepared = paths
        .into_iter()
        .map(|path| {
            let resolved = match ffrm::block_reason(&path) {
                Some(reason) => Err(admin_failure(reason)),
                None => std::path::absolute(&path)
                    .map_err(|error| admin_failure(format!("无法确定完整路径：{error}"))),
            };
            (path, resolved)
        })
        .collect::<Vec<_>>();
    // 批次里没有可尝试的路径时，不请求 UAC 授权。
    let mut batch = if prepared.iter().any(|(_, resolved)| resolved.is_ok()) {
        match AdminBatch::start() {
            Ok(batch) => Ok(batch),
            Err(AdminError::Cancelled) => return Outcome::AdminCancelled,
            Err(AdminError::Failed(error)) => Err(format!("无法启动管理员删除：{error}")),
        }
    } else {
        Err(String::new())
    };
    let results = prepared.into_iter().map(|(path, resolved)| {
        let result = resolved.and_then(|absolute| match &mut batch {
            Ok(connection) => match connection.delete(&absolute, unlock, force) {
                Ok(result) => result,
                Err(error) => {
                    let reason = format!("管理员删除未返回结果，请检查路径后再重试：{error}");
                    batch = Err(reason.clone());
                    Err(admin_failure(reason))
                }
            },
            Err(reason) => Err(admin_failure(reason.clone())),
        });
        (path, result)
    });
    finish_delete(results, false, unlock)
}

#[cfg(windows)]
fn admin_failure(reason: impl Into<String>) -> DeleteFailure {
    DeleteFailure {
        reason: reason.into(),
        during_unlock: false,
        access_denied: false,
    }
}

fn finish_delete(
    results: impl IntoIterator<Item = (PathBuf, Result<(), DeleteFailure>)>,
    can_elevate: bool,
    unlock: bool,
) -> Outcome {
    let mut failures = Vec::new();
    let mut removed = Vec::new();
    let mut details = Vec::new();
    for (path, result) in results {
        match result {
            Ok(()) => removed.push(path),
            Err(error) => {
                let mark = classify_path(&path);
                let suggest_unlock = !unlock && mark == Mark::Locked;
                let can_retry = can_elevate && !suggest_unlock && mark != Mark::Critical;
                failures.push(failure(&path, error, can_retry, suggest_unlock));
                details.push((path, mark));
            }
        }
    }
    Outcome::Done {
        failures,
        removed,
        details,
    }
}

fn classify_path(path: &Path) -> Mark {
    match ffrm::inspect(path) {
        Ok(inspection) => classify(&inspection),
        Err(_) => Mark::Error,
    }
}

fn classify(inspection: &Inspection) -> Mark {
    if inspection.lockers.is_empty() && !inspection.sharing_violation {
        return Mark::Free;
    }
    if inspection.lockers.is_empty() {
        return Mark::Unlisted;
    }
    if inspection.lockers.iter().any(ffrm::is_critical) {
        return Mark::Critical;
    }
    Mark::Locked
}

fn failure(path: &Path, error: DeleteFailure, can_elevate: bool, suggest_unlock: bool) -> Failure {
    Failure {
        path: path.to_path_buf(),
        reason: error.reason,
        unlock: error.during_unlock,
        access_denied: error.access_denied,
        retry_admin: can_elevate && error.access_denied,
        suggest_unlock,
    }
}

impl Render for Desktop {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let busy = self.busy;
        let has_items = !self.items.is_empty();
        let count = self.items.len();
        div()
            .id("ffrm-root")
            .size_full()
            .flex()
            .flex_col()
            .bg(rgb(CANVAS))
            .text_color(rgb(CREAM))
            .font_family(platform::ui_font())
            .on_drop(cx.listener(|this, dropped: &ExternalPaths, _window, cx| {
                this.page = Page::Queue;
                this.add_paths(dropped.paths(), cx);
            }))
            .child(title_bar(self, window, cx))
            .child(
                div()
                    .relative()
                    .flex_1()
                    .min_h_0()
                    .flex()
                    .flex_col()
                    .overflow_hidden()
                    .when(self.page == Page::Queue, |layer| {
                        layer
                            .child(queue(self, busy, has_items, count, cx))
                            .when(!busy && !self.failures.is_empty(), |layer| {
                                layer.child(failure_dialog(self, cx))
                            })
                    })
                    .when(self.page == Page::Settings, |layer| {
                        layer.child(settings_page(self, cx))
                    }),
            )
    }
}

fn title_bar(
    desktop: &Desktop,
    window: &mut Window,
    cx: &mut Context<Desktop>,
) -> impl IntoElement {
    let lang = desktop.lang;
    let pinned = desktop.pinned;
    let bar = div()
        .h(px(48.))
        .w_full()
        .flex()
        .items_center()
        .child(
            div()
                .id("window-drag")
                .flex_1()
                .min_w_0()
                .h_full()
                .flex()
                .items_center()
                .px_8()
                .when(platform::title_inset() > 0., |drag| {
                    drag.pl(px(platform::title_inset()))
                })
                .text_sm()
                .font_weight(FontWeight::MEDIUM)
                .window_control_area(WindowControlArea::Drag)
                .child(div().truncate().child(window_title(lang))),
        )
        .child(language_switch(lang, desktop.lang_anim, cx))
        .child(settings_button(desktop.page == Page::Settings, lang, cx))
        .child(pin_button(pinned, text(lang, "前置", "Pin"), cx));
    #[cfg(windows)]
    let bar = bar.child(window_controls(window.is_maximized(), cx));
    #[cfg(not(windows))]
    let _ = window;
    bar
}

#[cfg(windows)]
fn window_controls(maximized: bool, cx: &mut Context<Desktop>) -> impl IntoElement {
    div()
        .flex()
        .h_full()
        .child(chrome_button(
            "window-min",
            ChromeIcon::Minimize,
            false,
            cx.listener(|_this, _event, window, _cx| {
                window.minimize_window();
            }),
        ))
        .child(chrome_button(
            "window-max",
            if maximized {
                ChromeIcon::Restore
            } else {
                ChromeIcon::Maximize
            },
            false,
            cx.listener(|this, _event, window, cx| {
                let pinned = this.pinned;
                platform::toggle_zoom(window);
                window.on_next_frame(move |window, _cx| {
                    if pinned {
                        platform::set_topmost(window, true);
                    }
                    window.refresh();
                });
                cx.notify();
            }),
        ))
        .child(chrome_button(
            "window-close",
            ChromeIcon::Close,
            true,
            cx.listener(|_this, _event, window, _cx| {
                window.remove_window();
            }),
        ))
}

fn language_switch(lang: Lang, generation: usize, cx: &mut Context<Desktop>) -> impl IntoElement {
    const SLOT: f32 = 48.;
    const PAD: f32 = 2.;
    let target = if lang == Lang::En { 1. } else { 0. };
    let origin = if generation == 0 { target } else { 1. - target };
    let duration = if generation == 0 { 1 } else { 220 };
    let animation = Animation::new(Duration::from_millis(duration)).with_easing(ease_in_out);
    div()
        .relative()
        .mr_3()
        .w(px(PAD * 2. + SLOT * 2.))
        .h(px(28.))
        .rounded_full()
        .bg(rgb(INK))
        .child(
            div()
                .absolute()
                .top(px(PAD))
                .w(px(SLOT))
                .h(px(24.))
                .rounded_full()
                .bg(rgb(CREAM))
                .with_animation(
                    ("lang-thumb", generation),
                    animation.clone(),
                    move |thumb, delta| {
                        let x = origin + (target - origin) * delta;
                        thumb.left(px(PAD + x * SLOT))
                    },
                ),
        )
        .child(
            div()
                .absolute()
                .top(px(PAD))
                .left(px(PAD))
                .h(px(24.))
                .flex()
                .child(language_option(
                    "lang-zh",
                    "中文",
                    false,
                    Lang::Zh,
                    origin,
                    target,
                    generation,
                    animation.clone(),
                    cx,
                ))
                .child(language_option(
                    "lang-en",
                    "EN",
                    true,
                    Lang::En,
                    origin,
                    target,
                    generation,
                    animation,
                    cx,
                )),
        )
}

fn language_option(
    id: &'static str,
    label: &'static str,
    english: bool,
    target: Lang,
    origin: f32,
    to: f32,
    generation: usize,
    animation: Animation,
    cx: &mut Context<Desktop>,
) -> impl IntoElement {
    div()
        .id(id)
        .w(px(48.))
        .h(px(24.))
        .flex()
        .items_center()
        .justify_center()
        .text_size(px(12.))
        .cursor_pointer()
        .on_click(cx.listener(move |this, _event, window, cx| {
            this.choose_language(target, window, cx);
        }))
        .child(label)
        .with_animation((id, generation), animation, move |item, delta| {
            let x = origin + (to - origin) * delta;
            let coverage = if english { x } else { 1. - x };
            item.text_size(px(12.))
                .text_color(rgb(mix_rgb(STONE, CANVAS, coverage)))
        })
}

fn mix_rgb(from: u32, to: u32, t: f32) -> u32 {
    let t = t.clamp(0., 1.);
    let channel = |shift: u32| {
        let start = ((from >> shift) & 0xff) as f32;
        let end = ((to >> shift) & 0xff) as f32;
        (start + (end - start) * t).round() as u32
    };
    (channel(16) << 16) | (channel(8) << 8) | channel(0)
}

fn settings_button(open: bool, lang: Lang, cx: &mut Context<Desktop>) -> impl IntoElement {
    let mut button = div()
        .id("window-settings")
        .w(px(88.))
        .h_full()
        .flex()
        .items_center()
        .justify_center()
        .text_xs()
        .cursor_pointer()
        .on_click(cx.listener(|this, _event, _window, cx| {
            this.toggle_settings(cx);
        }));
    if open {
        button = button.bg(rgb(BRASS)).text_color(rgb(CANVAS));
    } else {
        button = button.text_color(rgb(STONE));
    }
    button
        .hover(move |style| {
            if open {
                style.bg(rgb(0xd4b896)).text_color(rgb(CANVAS))
            } else {
                style.bg(rgb(INK)).text_color(rgb(CREAM))
            }
        })
        .active(|style| style.bg(rgb(0x8d7350)).text_color(rgb(CREAM)))
        .child(text(lang, "设置", "Settings"))
}

fn pin_button(pinned: bool, label: &'static str, cx: &mut Context<Desktop>) -> impl IntoElement {
    let mut button = div()
        .id("window-pin")
        .w(px(64.))
        .h_full()
        .flex()
        .items_center()
        .justify_center()
        .text_xs()
        .cursor_pointer()
        .on_click(cx.listener(|this, _event, window, cx| {
            this.toggle_pin(window, cx);
        }));
    if pinned {
        button = button.bg(rgb(BRASS)).text_color(rgb(CANVAS));
    } else {
        button = button.text_color(rgb(STONE));
    }
    button
        .hover(move |style| {
            if pinned {
                style.bg(rgb(0xd4b896)).text_color(rgb(CANVAS))
            } else {
                style.bg(rgb(INK)).text_color(rgb(CREAM))
            }
        })
        .active(|style| style.bg(rgb(0x8d7350)).text_color(rgb(CREAM)))
        .child(label)
}

#[cfg(windows)]
#[derive(Clone, Copy)]
enum ChromeIcon {
    Minimize,
    Maximize,
    Restore,
    Close,
}

#[cfg(windows)]
fn chrome_icon(icon: ChromeIcon) -> &'static str {
    match icon {
        ChromeIcon::Minimize => "chrome/minimize.svg",
        ChromeIcon::Maximize => "chrome/maximize.svg",
        ChromeIcon::Restore => "chrome/restore.svg",
        ChromeIcon::Close => "chrome/close.svg",
    }
}

#[cfg(windows)]
fn chrome_button(
    id: &'static str,
    icon: ChromeIcon,
    close: bool,
    click: impl Fn(&gpui::ClickEvent, &mut Window, &mut App) + 'static,
) -> impl IntoElement {
    let pressed = if close { CREAM } else { BRASS };
    div()
        .id(id)
        .group(id)
        .w(px(46.))
        .h_full()
        .flex()
        .items_center()
        .justify_center()
        .cursor_pointer()
        .hover(move |style| {
            if close {
                style.bg(rgb(DELETE))
            } else {
                style.bg(rgb(INK))
            }
        })
        .active(move |style| {
            if close {
                style.bg(rgb(DELETE_PRESSED))
            } else {
                style.bg(rgb(0x2a261f))
            }
        })
        .on_click(click)
        .child(
            svg()
                .path(chrome_icon(icon))
                .id(chrome_icon(icon))
                .flex_shrink_0()
                .w(px(12.))
                .h(px(12.))
                .text_color(rgb(STONE))
                .group_hover(id, |style| style.text_color(rgb(CREAM)))
                .group_active(id, move |style| style.text_color(rgb(pressed))),
        )
}

struct ChromeAssets;

impl AssetSource for ChromeAssets {
    fn load(&self, path: &str) -> gpui::Result<Option<std::borrow::Cow<'static, [u8]>>> {
        let svg: &[u8] = match path {
            "chrome/minimize.svg" => include_bytes!("../assets/chrome/minimize.svg"),
            "chrome/maximize.svg" => include_bytes!("../assets/chrome/maximize.svg"),
            "chrome/restore.svg" => include_bytes!("../assets/chrome/restore.svg"),
            "chrome/close.svg" => include_bytes!("../assets/chrome/close.svg"),
            "chrome/github.svg" => include_bytes!("../assets/chrome/github.svg"),
            _ => return Ok(None),
        };
        Ok(Some(std::borrow::Cow::Borrowed(svg)))
    }

    fn list(&self, _path: &str) -> gpui::Result<Vec<SharedString>> {
        Ok(Vec::new())
    }
}

fn queue_count(count: usize) -> impl IntoElement {
    let filled = count > 0;
    div()
        .h(px(18.))
        .min_w(px(18.))
        .px(px(6.))
        .rounded_full()
        .flex()
        .items_center()
        .justify_center()
        .text_xs()
        .bg(rgb(if filled { 0x2a241c } else { INK }))
        .text_color(rgb(if filled { BRASS } else { STONE }))
        .child(count.to_string())
}

fn queue(
    desktop: &Desktop,
    busy: bool,
    has_items: bool,
    count: usize,
    cx: &mut Context<Desktop>,
) -> impl IntoElement {
    div()
        .flex_1()
        .min_h_0()
        .flex()
        .flex_col()
        .px_8()
        .pb_6()
        .gap_4()
        .child(
            div()
                .flex()
                .items_center()
                .gap_2()
                .child(div().text_sm().text_color(rgb(STONE)).child(text(
                    desktop.lang,
                    "队列",
                    "Queue",
                )))
                .child(queue_count(count))
                .when(busy, |row| {
                    let label = if desktop.admin_running {
                        text(
                            desktop.lang,
                            "正在处理管理员删除",
                            "Processing administrator deletion",
                        )
                    } else {
                        text(desktop.lang, "正在处理", "Working")
                    };
                    row.child(div().text_xs().text_color(rgb(BRASS)).child(label))
                })
                .when(desktop.admin_cancelled && !busy, |row| {
                    row.child(
                        div()
                            .text_xs()
                            .text_color(rgb(BRASS))
                            .child(admin_cancelled(desktop.lang)),
                    )
                }),
        )
        .child(file_list(desktop, cx))
        .child(toggles(desktop, cx))
        .child(actions(
            desktop.lang,
            busy,
            has_items,
            desktop.admin_delete_enabled(),
            cx,
        ))
}

fn file_list(desktop: &Desktop, cx: &mut Context<Desktop>) -> impl IntoElement {
    let rows = desktop.items.iter().enumerate().map(|(index, item)| {
        let path = item.path.clone();
        let name = item
            .path
            .file_name()
            .map(|name| name.to_string_lossy().into_owned())
            .unwrap_or_else(|| item.path.display().to_string());
        let mark = item.mark;
        div()
            .id(("row", index))
            .w_full()
            .flex()
            .items_center()
            .gap_3()
            .px_5()
            .py_3()
            .border_b_1()
            .border_color(rgb(LINE))
            .child(div().flex_1().min_w_0().text_sm().truncate().child(name))
            .child(status_mark(mark, desktop.lang))
            .child(
                div()
                    .id(("remove", index))
                    .text_xs()
                    .text_color(rgb(STONE))
                    .cursor_pointer()
                    .hover(|style| style.text_xs().text_color(rgb(CREAM)))
                    .active(|style| style.text_xs().text_color(rgb(BRASS)))
                    .on_click(cx.listener(move |this, _event, _window, cx| {
                        if this.busy {
                            return;
                        }
                        this.items.retain(|item| item.path != path);
                        cx.notify();
                    }))
                    .child(text(desktop.lang, "移出", "Remove")),
            )
    });
    let mut list = div()
        .id("file-list")
        .flex_1()
        .min_h_0()
        .w_full()
        .my(px(LIST_RADIUS))
        .overflow_y_scroll()
        .scrollbar_width(px(14.))
        .track_scroll(&desktop.scroll)
        .flex()
        .flex_col();
    if desktop.items.is_empty() {
        list = list.child(
            div()
                .flex_1()
                .flex()
                .flex_col()
                .items_center()
                .justify_center()
                .gap_2()
                .child(div().text_sm().text_color(rgb(STONE)).child(text(
                    desktop.lang,
                    "拖入文件或文件夹",
                    "Drop files or folders",
                ))),
        );
    } else {
        list = list.children(rows);
    }
    div()
        .relative()
        .flex_1()
        .min_h_0()
        .w_full()
        .rounded(px(LIST_RADIUS))
        .bg(rgb(INK))
        .overflow_hidden()
        .flex()
        .flex_col()
        .drag_over::<ExternalPaths>(|style, _paths, _window, _cx| style.bg(rgb(0x242019)))
        .child(list)
        .child(queue_scrollbar(desktop.scroll.clone(), cx))
        .when(desktop.waiting_for_unlock(), |shell| {
            shell.child(wait_mask(desktop.lang))
        })
}

fn status_mark(mark: Mark, lang: Lang) -> impl IntoElement {
    let (label, color, fill_color) = match mark {
        Mark::Checking => (text(lang, "查看", "Check"), STONE, 0x2a261f),
        Mark::Free => (text(lang, "空闲", "Free"), 0x9cba90, 0x243028),
        Mark::Locked => (text(lang, "占用", "Busy"), 0xe7b2a6, 0x3a2420),
        Mark::Critical => (text(lang, "关键", "Critical"), 0xf0d7a2, 0x3a3224),
        Mark::Unlisted => (text(lang, "未知", "Unknown"), BRASS, 0x2a241c),
        Mark::Error => (text(lang, "异常", "Error"), 0xe7b2a6, 0x3a2420),
    };
    div()
        .h(px(22.))
        .px_2()
        .rounded_full()
        .flex()
        .items_center()
        .flex_shrink_0()
        .text_xs()
        .bg(rgb(fill_color))
        .text_color(rgb(color))
        .child(label)
}

fn wait_mask(lang: Lang) -> impl IntoElement {
    div()
        .id("unlock-wait")
        .absolute()
        .top_0()
        .left_0()
        .right_0()
        .bottom_0()
        .flex()
        .items_center()
        .justify_center()
        .rounded(px(LIST_RADIUS))
        .bg(gpui::hsla(0., 0., 0., 0.55))
        .on_click(|_, _, _| {})
        .child(
            div()
                .px_5()
                .h(px(40.))
                .rounded_full()
                .bg(rgb(0x242019))
                .flex()
                .items_center()
                .text_sm()
                .child(text(lang, "正在解除占用", "Unlocking")),
        )
}

fn failure_dialog(desktop: &Desktop, cx: &mut Context<Desktop>) -> impl IntoElement {
    let lang = desktop.lang;
    let unlock = desktop.failures.iter().any(|failure| failure.unlock);
    let delete = desktop.failures.iter().any(|failure| !failure.unlock);
    let title = match (unlock, delete) {
        (true, false) => text(lang, "解锁失败", "Unlock failed"),
        (false, true) => text(lang, "删除失败", "Delete failed"),
        _ => text(lang, "没有完成", "Incomplete"),
    };
    div()
        .absolute()
        .top_0()
        .left_0()
        .right_0()
        .bottom_0()
        .flex()
        .items_center()
        .justify_center()
        .bg(gpui::hsla(0., 0., 0., 0.55))
        .child(
            div()
                .w(px(420.))
                .max_h(px(360.))
                .rounded_2xl()
                .bg(rgb(0x242019))
                .p_5()
                .flex()
                .flex_col()
                .gap_3()
                .child(div().text_sm().child(title))
                .when(desktop.admin_cancelled, |panel| {
                    panel.child(div().text_xs().text_color(rgb(BRASS)).child(admin_cancelled(lang)))
                })
                .child(
                    div()
                        .id("failure-list")
                        .flex_1()
                        .min_h_0()
                        .overflow_y_scroll()
                        .flex()
                        .flex_col()
                        .gap_2()
                        .children(desktop.failures.iter().map(|failure| {
                            div()
                                .flex()
                                .flex_col()
                                .gap_1()
                                .child(div().text_sm().child(failure.path.display().to_string()))
                                .child(
                                    div()
                                        .text_xs()
                                        .text_color(rgb(STONE))
                                        .child(failure.reason.clone()),
                                )
                                .when(failure.suggest_unlock, |row| {
                                    row.child(div().text_xs().text_color(rgb(STONE)).child(text(
                                        lang,
                                        "该项目仍被占用，请勾选「先解除占用」后重试。",
                                        "This item is in use. Enable Unlock first and try again.",
                                    )))
                                })
                                .when(failure.access_denied && !failure.retry_admin && !failure.suggest_unlock, |row| {
                                    row.child(div().text_xs().text_color(rgb(STONE)).child(text(
                                        lang,
                                        "请检查文件、父目录或占用进程的权限。",
                                        "Check permissions on the file, its parent folder, or the locking process.",
                                    )))
                                })
                        })),
                )
                .child(
                    div()
                        .flex()
                        .justify_end()
                        .gap_2()
                        .when(desktop.failures.iter().any(|item| item.retry_admin), |row| {
                            row.child(action_button(
                                "retry-admin",
                                text(lang, "以管理员身份重试", "Retry as administrator"),
                                true,
                                true,
                                cx.listener(|this, _event, _window, cx| this.retry_admin(cx)),
                            ))
                        })
                        .child(action_button(
                            "failure-close",
                            text(lang, "知道了", "OK"),
                            false,
                            true,
                            cx.listener(|this, _event, _window, cx| {
                                this.failures.clear();
                                cx.notify();
                            }),
                        )),
                ),
        )
}

fn admin_cancelled(lang: Lang) -> &'static str {
    text(
        lang,
        "已取消管理员授权，文件仍在队列中。",
        "Authorization canceled. Items remain in the queue.",
    )
}

fn scroll_thumb(
    handle: &ScrollHandle,
    track_top: gpui::Pixels,
    travel: gpui::Pixels,
    max: gpui::Pixels,
    cursor_y: gpui::Pixels,
    grab: gpui::Pixels,
) {
    let top = (cursor_y - track_top - grab).clamp(px(0.), travel);
    handle.set_offset(point(px(0.), -max * (top / travel)));
}

fn queue_scrollbar(handle: ScrollHandle, cx: &mut Context<Desktop>) -> impl IntoElement {
    let entity = cx.entity().clone();
    canvas(
        |_, _, _| (),
        move |bounds, _, window, cx| {
            let max = handle.max_offset().height;
            let viewport = handle.bounds().size.height;
            if max <= px(1.) || viewport <= px(1.) || bounds.size.height <= px(1.) {
                return;
            }
            let track = bounds.size.height;
            let thumb_h = (track * (viewport / (viewport + max)))
                .max(px(28.))
                .min(track);
            let travel = (track - thumb_h).max(px(1.));
            let thumb_y = travel * ((-handle.offset().y) / max).clamp(0., 1.);
            let thumb_w = px(4.);
            let thumb_bounds = Bounds::new(
                point(
                    bounds.origin.x + bounds.size.width - thumb_w - px(5.),
                    bounds.origin.y + thumb_y,
                ),
                size(thumb_w, thumb_h),
            );
            let dragging = entity.read(cx).scroll_grab.is_some();
            window.paint_quad(
                fill(thumb_bounds, rgb(if dragging { CREAM } else { STONE })).corner_radii(px(2.)),
            );

            let track_top = bounds.origin.y;
            window.on_mouse_event({
                let entity = entity.clone();
                let handle = handle.clone();
                move |event: &gpui::MouseDownEvent, _, _, cx| {
                    if event.button != gpui::MouseButton::Left || !bounds.contains(&event.position)
                    {
                        return;
                    }
                    let local = event.position.y - track_top;
                    let grab = if local >= thumb_y && local <= thumb_y + thumb_h {
                        local - thumb_y
                    } else {
                        thumb_h * 0.5
                    };
                    scroll_thumb(&handle, track_top, travel, max, event.position.y, grab);
                    entity.update(cx, |this, cx| {
                        this.scroll_grab = Some(grab);
                        cx.notify();
                    });
                }
            });
            window.on_mouse_event({
                let entity = entity.clone();
                let handle = handle.clone();
                move |event: &gpui::MouseMoveEvent, _, _, cx| {
                    if !event.dragging() {
                        return;
                    }
                    let Some(grab) = entity.read(cx).scroll_grab else {
                        return;
                    };
                    scroll_thumb(&handle, track_top, travel, max, event.position.y, grab);
                    cx.notify(entity.entity_id());
                }
            });
            window.on_mouse_event({
                let entity = entity.clone();
                move |_event: &gpui::MouseUpEvent, _, _, cx| {
                    entity.update(cx, |this, cx| {
                        if this.scroll_grab.take().is_some() {
                            cx.notify();
                        }
                    });
                }
            });
        },
    )
    .absolute()
    .top(px(LIST_RADIUS))
    .bottom(px(LIST_RADIUS))
    .right_0()
    .w(px(18.))
    .cursor_pointer()
}

fn toggles(desktop: &Desktop, cx: &mut Context<Desktop>) -> impl IntoElement {
    let row = div()
        .flex()
        .gap_3()
        .child(toggle(
            "unlock",
            text(desktop.lang, "先解除占用", "Unlock first"),
            desktop.unlock,
            cx.listener(|this, _event, _window, cx| this.toggle_unlock(cx)),
        ))
        .child(toggle(
            "force",
            text(desktop.lang, "强制结束", "Force quit"),
            desktop.force,
            cx.listener(|this, _event, _window, cx| this.toggle_force(cx)),
        ));
    #[cfg(windows)]
    let row = row.child(toggle(
        "admin-delete",
        text(desktop.lang, "管理员权限删除", "Administrator deletion"),
        desktop.admin_delete,
        cx.listener(|this, _event, _window, cx| this.toggle_admin_delete(cx)),
    ));
    row
}

fn toggle(
    id: &'static str,
    title: &'static str,
    on: bool,
    click: impl Fn(&gpui::ClickEvent, &mut Window, &mut App) + 'static,
) -> impl IntoElement {
    div()
        .id(id)
        .flex_1()
        .min_w_0()
        .h(px(48.))
        .px_4()
        .rounded_2xl()
        .bg(rgb(INK))
        .flex()
        .items_center()
        .justify_between()
        .gap_3()
        .cursor_pointer()
        .hover(|style| style.bg(rgb(0x242019)))
        .active(|style| style.bg(rgb(0x2a261f)))
        .on_click(click)
        .child(div().min_w_0().text_sm().truncate().child(title))
        .child(switch(on))
}

fn switch(on: bool) -> impl IntoElement {
    let mut track = div()
        .w(px(36.))
        .h(px(20.))
        .rounded_full()
        .px(px(2.))
        .flex()
        .items_center()
        .flex_shrink_0();
    if on {
        track = track.bg(rgb(CREAM)).justify_end();
    } else {
        track = track.bg(rgb(LINE)).justify_start();
    }
    track.child(
        div()
            .size_4()
            .rounded_full()
            .bg(rgb(if on { CANVAS } else { STONE })),
    )
}

fn actions(
    lang: Lang,
    busy: bool,
    has_items: bool,
    admin: bool,
    cx: &mut Context<Desktop>,
) -> impl IntoElement {
    let enabled = has_items && !busy;
    div()
        .flex()
        .justify_end()
        .gap_2()
        .child(action_button(
            "refresh",
            text(lang, "查看占用", "Check locks"),
            false,
            enabled,
            cx.listener(|this, _event, _window, cx| this.run_job(cx, Job::Refresh)),
        ))
        .child(action_button(
            "unlock-btn",
            text(lang, "解除占用", "Unlock"),
            false,
            enabled,
            cx.listener(|this, _event, _window, cx| this.run_job(cx, Job::Unlock)),
        ))
        .child(action_button(
            "delete-btn",
            if admin {
                text(lang, "以管理员身份删除", "Delete as administrator")
            } else {
                text(lang, "删除", "Delete")
            },
            true,
            enabled,
            cx.listener(|this, _event, _window, cx| this.run_job(cx, Job::Delete)),
        ))
}

fn action_button(
    id: &'static str,
    label: impl Into<SharedString>,
    danger: bool,
    enabled: bool,
    click: impl Fn(&gpui::ClickEvent, &mut Window, &mut App) + 'static,
) -> impl IntoElement {
    let label = label.into();
    let mut button = div()
        .id(id)
        .h(px(36.))
        .px_4()
        .rounded_full()
        .flex()
        .items_center()
        .text_sm()
        .cursor_pointer();
    if danger {
        button = button.bg(rgb(DELETE)).text_color(rgb(CREAM));
    } else {
        button = button
            .border_1()
            .border_color(rgb(LINE))
            .text_color(rgb(CREAM));
    }
    if !enabled {
        button = button.opacity(0.4);
    }
    button
        .hover(move |style| {
            if enabled && !danger {
                style.border_color(rgb(BRASS))
            } else if enabled {
                style.opacity(0.88)
            } else {
                style
            }
        })
        .active(move |style| {
            if enabled && danger {
                style.bg(rgb(DELETE_PRESSED))
            } else if enabled {
                style.bg(rgb(PRESSED))
            } else {
                style
            }
        })
        .on_click(move |event, window, cx| {
            if enabled {
                click(event, window, cx);
            }
        })
        .child(label)
}

fn update_in_progress(state: &UpdateState) -> bool {
    matches!(state, UpdateState::Downloading(_) | UpdateState::Installing)
}

fn progress_button(label: String, fraction: f32) -> gpui::AnyElement {
    let fraction = fraction.clamp(0., 1.);
    let mut button = div()
        .id("install-update")
        .h(px(36.))
        .px_4()
        .flex()
        .items_center()
        .rounded_full()
        .border_1()
        .border_color(rgb(LINE))
        .text_sm()
        .text_color(rgb(CREAM));
    // 子元素的背景只按矩形裁剪，圆角裁不住。进度画在按钮自己的背景上。
    if fraction >= 1. {
        button = button.bg(rgb(PRESSED));
    } else if fraction > 0. {
        let cut = fraction.clamp(0.001, 0.999);
        button = button.bg(linear_gradient(
            90.,
            linear_color_stop(rgb(PRESSED), cut),
            linear_color_stop(hsla(0., 0., 0., 0.), (cut + 0.001).min(1.)),
        ));
    }
    button.child(label).into_any_element()
}

fn settings_page(desktop: &Desktop, cx: &mut Context<Desktop>) -> impl IntoElement {
    div()
        .id("settings-page")
        .flex_1()
        .min_h_0()
        .flex()
        .flex_col()
        .overflow_hidden()
        .child(settings_heading(desktop.lang, cx))
        .child(
            div()
                .id("settings-scroll")
                .flex_1()
                .min_h_0()
                .overflow_y_scroll()
                .flex()
                .flex_col()
                .px_8()
                .pt_4()
                .pb_6()
                .gap_4()
                .child(version_card(desktop, cx))
                .child(default_settings(desktop, cx))
                .child(context_menu_section(desktop, cx)),
        )
}

fn settings_heading(lang: Lang, cx: &mut Context<Desktop>) -> impl IntoElement {
    div()
        .flex_shrink_0()
        .px_8()
        .flex()
        .items_center()
        .child(action_button(
            "settings-back",
            text(lang, "返回", "Back"),
            false,
            true,
            cx.listener(|this, _event, _window, cx| {
                this.page = Page::Queue;
                cx.notify();
            }),
        ))
}

fn version_card(desktop: &Desktop, cx: &mut Context<Desktop>) -> impl IntoElement {
    let lang = desktop.lang;
    div()
        .h(px(48.))
        .flex_shrink_0()
        .px_4()
        .rounded_2xl()
        .bg(rgb(INK))
        .flex()
        .items_center()
        .justify_between()
        .text_sm()
        .line_height(px(20.))
        .child(
            div()
                .flex()
                .items_center()
                .gap_2()
                .child(
                    div()
                        .text_sm()
                        .line_height(px(20.))
                        .text_color(rgb(STONE))
                        .child(text(lang, "版本号", "Version")),
                )
                .child(github_button()),
        )
        .child(
            div()
                .flex()
                .items_center()
                .gap_3()
                .child(
                    div()
                        .text_sm()
                        .line_height(px(20.))
                        .font_weight(FontWeight::MEDIUM)
                        .child(env!("CARGO_PKG_VERSION")),
                )
                .child(version_status(desktop, cx))
                .child(action_button(
                    "check-update",
                    text(lang, "检查新版", "Check again"),
                    false,
                    !update_in_progress(&desktop.update),
                    cx.listener(|this, _event, _window, cx| this.check_update(cx)),
                )),
        )
}

fn github_button() -> impl IntoElement {
    div()
        .id("open-github")
        .group("open-github")
        .w(px(28.))
        .h(px(28.))
        .flex()
        .items_center()
        .justify_center()
        .rounded_full()
        .cursor_pointer()
        .hover(|style| style.bg(rgb(PRESSED)))
        .active(|style| style.bg(rgb(LINE)))
        .on_click(|_event, _window, _cx| open_repo())
        .child(
            svg()
                .path("chrome/github.svg")
                .id("chrome/github.svg")
                .flex_shrink_0()
                .w(px(16.))
                .h(px(16.))
                .text_color(rgb(STONE))
                .group_hover("open-github", |style| style.text_color(rgb(CREAM)))
                .group_active("open-github", |style| style.text_color(rgb(BRASS))),
        )
}

fn open_repo() {
    platform::open_url("https://github.com/gaoyia/ffrm");
}

fn version_status(desktop: &Desktop, cx: &mut Context<Desktop>) -> gpui::AnyElement {
    let lang = desktop.lang;
    let (caption, color) = match &desktop.update {
        UpdateState::Available(version) => {
            let label = match lang {
                Lang::Zh => format!("可更新到 {version}"),
                Lang::En => format!("Update to {version}"),
            };
            return action_button(
                "install-update",
                label,
                false,
                true,
                cx.listener(|this, _, _, cx| {
                    this.install_update(cx);
                }),
            )
            .into_any_element();
        }
        UpdateState::Downloading(percent) => {
            let (label, fraction) = match percent {
                Some(percent) => (
                    match lang {
                        Lang::Zh => format!("下载中 {percent}%"),
                        Lang::En => format!("Downloading {percent}%"),
                    },
                    *percent as f32 / 100.,
                ),
                None => (text(lang, "正在下载", "Downloading").to_string(), 0.),
            };
            return progress_button(label, fraction);
        }
        UpdateState::Installing => {
            return progress_button(text(lang, "正在更新", "Updating").to_string(), 1.);
        }
        UpdateState::Checking => (text(lang, "正在检查", "Checking").to_string(), STONE),
        UpdateState::Current => (text(lang, "已是最新", "Up to date").to_string(), STONE),
        UpdateState::Missing => (
            text(lang, "暂无发布版本", "No release yet").to_string(),
            STONE,
        ),
        UpdateState::Failed => (text(lang, "检查失败", "Check failed").to_string(), 0xe7b2a6),
        UpdateState::UpdateFailed => (
            text(lang, "更新失败", "Update failed").to_string(),
            0xe7b2a6,
        ),
    };
    div()
        .id("update-status")
        .text_sm()
        .line_height(px(20.))
        .font_weight(FontWeight::MEDIUM)
        .text_color(rgb(color))
        .child(caption)
        .into_any_element()
}

fn default_settings(desktop: &Desktop, cx: &mut Context<Desktop>) -> impl IntoElement {
    let lang = desktop.lang;
    let toggles = div()
        .flex()
        .flex_col()
        .gap_3()
        .pt_1()
        .child(toggle(
            "settings-unlock",
            text(lang, "先解除占用", "Unlock first"),
            desktop.unlock,
            cx.listener(|this, _event, _window, cx| this.toggle_unlock(cx)),
        ))
        .child(toggle(
            "settings-force",
            text(lang, "强制结束", "Force quit"),
            desktop.force,
            cx.listener(|this, _event, _window, cx| this.toggle_force(cx)),
        ));
    #[cfg(windows)]
    let toggles = toggles.child(toggle(
        "settings-admin-delete",
        text(lang, "管理员权限删除", "Administrator deletion"),
        desktop.admin_delete,
        cx.listener(|this, _event, _window, cx| this.toggle_admin_delete(cx)),
    ));
    div()
        .flex()
        .flex_col()
        .gap_2()
        .child(
            div()
                .text_sm()
                .text_color(rgb(STONE))
                .child(text(lang, "默认", "Defaults")),
        )
        .child(config_path_text(desktop, cx))
        .child(toggles.child(toggle(
            "settings-pin",
            text(lang, "窗口前置", "Keep in front"),
            desktop.pinned,
            cx.listener(|this, _event, window, cx| this.toggle_pin(window, cx)),
        )))
}

fn context_menu_section(desktop: &Desktop, cx: &mut Context<Desktop>) -> impl IntoElement {
    let lang = desktop.lang;
    let mut card = div()
        .rounded_2xl()
        .bg(rgb(INK))
        .p_4()
        .flex()
        .flex_col()
        .gap_3()
        .child(div().text_sm().child(menu_status(desktop.menu_state, lang)))
        .child(
            div()
                .flex()
                .gap_2()
                .child(action_button(
                    "menu-add",
                    text(lang, "添加到右键菜单", "Add to context menu"),
                    false,
                    true,
                    cx.listener(|this, _event, _window, cx| this.install_menu(cx)),
                ))
                .child(action_button(
                    "menu-remove",
                    text(lang, "移除右键菜单", "Remove from context menu"),
                    false,
                    true,
                    cx.listener(|this, _event, _window, cx| this.remove_menu(cx)),
                )),
        );
    if let Some(note) = &desktop.menu_note {
        card = card.child(
            div()
                .text_xs()
                .text_color(rgb(if note.ok { BRASS } else { 0xe7b2a6 }))
                .child(note.text.clone()),
        );
    }
    if let Some(hint) = menu::extra_hint(lang) {
        card = card.child(div().text_xs().text_color(rgb(STONE)).child(hint));
    }
    div()
        .flex()
        .flex_col()
        .gap_2()
        .child(
            div()
                .text_sm()
                .text_color(rgb(STONE))
                .child(text(lang, "右键菜单", "Context menu")),
        )
        .child(card)
}

fn menu_status(state: MenuState, lang: Lang) -> &'static str {
    match state {
        MenuState::Absent => text(lang, "未添加到右键菜单", "Not in the context menu"),
        MenuState::Current => text(lang, "已添加到右键菜单", "In the context menu"),
        MenuState::Other => text(
            lang,
            "右键菜单需要重新添加",
            "Add the context menu again to update it",
        ),
    }
}

fn config_path_text(desktop: &Desktop, cx: &mut Context<Desktop>) -> impl IntoElement {
    let path = config::config_path().display().to_string();
    let mut styled = StyledText::new(path.clone());
    if let Some(range) = selection_range(&path, desktop.config_anchor, desktop.config_head) {
        styled = styled.with_highlights([(
            range,
            HighlightStyle {
                color: Some(rgb(CREAM).into()),
                background_color: Some(rgb(0x6b5340).into()),
                ..Default::default()
            },
        )]);
    }
    let layout = styled.layout().clone();
    let move_layout = layout.clone();
    let mut block = div()
        .id("config-path")
        .w_full()
        .min_w_0()
        .text_xs()
        .text_color(rgb(STONE))
        .line_height(px(18.))
        .cursor_text()
        .track_focus(&desktop.config_focus)
        .on_mouse_down(
            MouseButton::Left,
            cx.listener(move |this, event: &MouseDownEvent, window, cx| {
                this.config_focus.focus(window);
                let path = config::config_path().display().to_string();
                if event.click_count >= 2 {
                    this.config_anchor = Some(0);
                    this.config_head = Some(path.len());
                } else {
                    let ix = char_index(&path, path_hit(&layout, event.position, path.len()));
                    this.config_anchor = Some(ix);
                    this.config_head = Some(ix);
                }
                this.config_dragging = true;
                cx.notify();
            }),
        )
        .on_mouse_move(
            cx.listener(move |this, event: &MouseMoveEvent, _window, cx| {
                if !this.config_dragging {
                    return;
                }
                let path = config::config_path().display().to_string();
                let ix = char_index(&path, path_hit(&move_layout, event.position, path.len()));
                if this.config_head != Some(ix) {
                    this.config_head = Some(ix);
                    cx.notify();
                }
            }),
        )
        .on_mouse_up(
            MouseButton::Left,
            cx.listener(|this, _event, _window, _cx| {
                this.config_dragging = false;
            }),
        )
        .on_mouse_up_out(
            MouseButton::Left,
            cx.listener(|this, _event, _window, _cx| {
                this.config_dragging = false;
            }),
        )
        .on_mouse_down_out(cx.listener(|this, _event, _window, cx| {
            if this.config_anchor.take().is_some() | this.config_head.take().is_some() {
                this.config_dragging = false;
                cx.notify();
            }
        }))
        .on_key_down(cx.listener(|this, event: &KeyDownEvent, _window, cx| {
            if !event.keystroke.modifiers.secondary() {
                return;
            }
            match event.keystroke.key.to_ascii_lowercase().as_str() {
                "a" => {
                    let len = config::config_path().display().to_string().len();
                    this.config_anchor = Some(0);
                    this.config_head = Some(len);
                    cx.stop_propagation();
                    cx.notify();
                }
                "c" => {
                    this.copy_config_path(cx);
                    cx.stop_propagation();
                }
                _ => {}
            }
        }))
        .child(styled);
    if let Some(error) = &desktop.config_error {
        block = block.child(
            div()
                .text_xs()
                .text_color(rgb(0xe7b2a6))
                .child(error.clone()),
        );
    }
    block
}

fn selection_range(
    path: &str,
    anchor: Option<usize>,
    head: Option<usize>,
) -> Option<std::ops::Range<usize>> {
    let (anchor, head) = anchor.zip(head)?;
    if anchor == head {
        return None;
    }
    let start = char_index(path, anchor.min(head));
    let end = char_index(path, anchor.max(head));
    (start < end).then_some(start..end)
}

fn path_hit(layout: &TextLayout, position: gpui::Point<gpui::Pixels>, len: usize) -> usize {
    let ix = match layout.index_for_position(position) {
        Ok(ix) | Err(ix) => ix,
    };
    ix.min(len)
}

fn char_index(text: &str, mut ix: usize) -> usize {
    if ix >= text.len() {
        return text.len();
    }
    while ix > 0 && !text.is_char_boundary(ix) {
        ix -= 1;
    }
    ix
}

pub fn run(initial: Vec<PathBuf>) {
    // 先把安装包里的旧配置搬出去，再清理临时文件并补签名。
    let _ = config::Config::load();
    update::clear_retired();
    let app = Application::new().with_assets(ChromeAssets);
    // 程序坞图标被点开、当前没有窗口时，系统会回调这里。
    app.on_reopen(|cx| {
        if cx.windows().is_empty() {
            open_main_window(cx, Vec::new());
            cx.activate(true);
        }
    });
    app.run(move |cx: &mut App| {
        open_main_window(cx, initial);
        // 红灯只关窗口。最后一个窗口关掉后退出，避免程序坞里留下空进程。
        cx.on_window_closed(|cx| {
            if cx.windows().is_empty() {
                cx.quit();
            }
        })
        .detach();
        cx.activate(true);
    });
}

fn open_main_window(cx: &mut App, initial: Vec<PathBuf>) {
    let (config, config_error) = Config::load();
    let lang = config.lang;
    let bounds = Bounds::centered(None, size(px(1120.), px(630.)), cx);
    cx.open_window(
        WindowOptions {
            window_bounds: Some(WindowBounds::Windowed(bounds)),
            titlebar: Some(platform::titlebar(window_title(lang))),
            window_min_size: Some(size(px(1120.), px(630.))),
            ..Default::default()
        },
        move |window, cx| {
            let pinned = config.pinned;
            window.on_next_frame(move |window, _cx| {
                platform::prepare_window(window, pinned);
            });
            cx.new(move |cx| {
                let mut desktop =
                    Desktop::from_config(config, config_error, cx.focus_handle().tab_stop(true));
                if !initial.is_empty() {
                    desktop.add_paths(&initial, cx);
                }
                desktop
            })
        },
    )
    .expect("无法打开窗口");
}
