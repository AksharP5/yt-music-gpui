//! Settings sections, controls, and selection menus.

use super::{super::*, overlay_surface};
use crate::input::{InputEvent, SearchInput};
use std::num::NonZeroU64;

fn discord_id(value: &str) -> Option<NonZeroU64> {
    let value = value.trim();
    if !(17..=20).contains(&value.len())
        || value.starts_with('0')
        || !value.bytes().all(|b| b.is_ascii_digit())
    {
        return None;
    }
    value.parse().ok()
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(in crate::app) enum SettingsSection {
    General,
    Playback,
    About,
}
#[derive(Clone, Copy, PartialEq, Eq)]
pub(in crate::app) enum SettingMenu {
    Speed,
    AudioQuality,
    VideoQuality,
}

const DIALOG_SURFACE: u32 = 0x333333;
/// Shown after a restart for a release whose earlier install found helpers only the installer upgrades.
#[cfg(not(target_os = "macos"))]
const INSTALLER_REQUIRED_REASON: &str =
    "This release updates its bundled helpers. Run the installer from the release page.";
/// On macOS a release is remembered only when its copy couldn't replace the app at quit.
#[cfg(target_os = "macos")]
const INSTALLER_REQUIRED_REASON: &str =
    "The new version couldn't replace this app, which is unchanged. Update from the release page.";

const SECTIONS: [(SettingsSection, &str); 3] = [
    (SettingsSection::General, "General"),
    (SettingsSection::Playback, "Playback"),
    (SettingsSection::About, "About"),
];

fn settings_row() -> Div {
    div().py(px(20.)).border_b_1().border_color(rgb(0x4e4e4e))
}

fn labeled_toggle(label: &'static str, toggle: Stateful<Div>) -> Div {
    div()
        .flex()
        .items_center()
        .justify_between()
        .gap(px(20.))
        .child(div().flex_1().min_w_0().text_size(px(16.)).child(label))
        .child(toggle)
}

fn about_row(title: &'static str, summary: impl Into<SharedString>) -> Div {
    settings_row()
        .flex()
        .flex_col()
        .gap(px(2.))
        .child(div().text_size(px(16.)).line_height(px(19.)).child(title))
        .child(
            div()
                .text_size(px(14.))
                .line_height(px(19.6))
                .text_color(rgb(0xaaaaaa))
                .child(summary.into()),
        )
}

fn toggle_switch(id: &'static str, checked: bool, theme: Theme) -> Stateful<Div> {
    div()
        .id(id)
        .keyboard_control_on(theme, rgb(DIALOG_SURFACE))
        .w(px(36.))
        .h(px(24.))
        .mr(px(9.))
        .flex_shrink_0()
        .flex()
        .items_center()
        .cursor_pointer()
        .child(
            div()
                .relative()
                .w(px(36.))
                .h(px(14.))
                .rounded_full()
                .bg(if checked {
                    rgba(0x3ea6ff4d).into()
                } else {
                    gpui::white().opacity(0.3)
                })
                .child(
                    div()
                        .absolute()
                        .top(px(-3.))
                        .left(px(if checked { 16. } else { 0. }))
                        .size(px(20.))
                        .rounded_full()
                        // The web's 5px CSS blur as GPUI's sigma.
                        .shadow(vec![
                            BoxShadow::new(px(0.), px(1.), gpui::black().opacity(0.6))
                                .blur_radius(px(2.5)),
                        ])
                        .bg(if checked {
                            rgb(0x3ea6ff)
                        } else {
                            rgb(0x909090)
                        }),
                ),
        )
}

impl SettingMenu {
    fn selected_index(self, library: &Library) -> Option<usize> {
        match self {
            Self::Speed => PlaybackSpeed::ALL
                .iter()
                .position(|speed| *speed == library.speed),
            Self::AudioQuality => AudioQuality::ALL
                .iter()
                .position(|quality| *quality == library.quality),
            Self::VideoQuality => VideoQuality::ALL
                .iter()
                .position(|quality| *quality == library.video_quality),
        }
    }
}

impl Music {
    pub(super) fn open_discord_input(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let input = cx.new(|cx| {
            let mut field = SearchInput::new(cx);
            field.set_placeholder("Application ID", cx);
            field.set_text_size(px(14.));
            field.set_line_height(px(20.));
            field
        });
        self.overlay_subscription =
            Some(
                cx.subscribe_in(&input, window, |view, _, event, window, cx| match event {
                    InputEvent::Submit => view.save_discord_id(window, cx),
                    InputEvent::Changed => cx.notify(),
                    InputEvent::Blur => view.close_overlay(window, cx),
                }),
            );
        self.discord_input = Some(input);
    }

    fn save_discord_id(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(input) = &self.discord_input else {
            return;
        };
        let Some(id) = discord_id(input.read(cx).value()) else {
            window.focus(&input.focus_handle(cx), cx);
            return;
        };
        self.library.discord_application_id = Some(id);
        self.library.discord_presence = false;
        self.save_preferences();
        window.focus(&self.overlay_focus, cx);
        self.overlay_subscription = None;
        self.discord_input = None;
        cx.notify();
    }

    fn discord_setting(&self, window: &Window, cx: &Context<Self>) -> Div {
        let action = |id: &'static str, text: &'static str| {
            div()
                .id(id)
                .keyboard_control_on(self.theme, rgb(DIALOG_SURFACE))
                .cursor_pointer()
                .text_size(px(14.))
                .text_color(rgb(0x3ea6ff))
                .hover(|s| s.underline())
                .child(text)
        };
        if let Some(id) = self.library.discord_application_id {
            return settings_row()
                .flex()
                .flex_col()
                .gap(px(8.))
                .child(labeled_toggle(
                    "Show what I'm listening to on Discord",
                    toggle_switch(
                        "discord-presence",
                        self.library.discord_presence,
                        self.theme,
                    )
                    .on_click(cx.listener(|view, _, _, cx| {
                        view.library.discord_presence = !view.library.discord_presence;
                        view.save_preferences();
                        view.publish_desktop();
                        cx.notify();
                    })),
                ))
                .when(!self.library.discord_presence, |row| {
                    row.child(
                        div()
                            .flex()
                            .flex_wrap()
                            .gap(px(12.))
                            .text_size(px(14.))
                            .text_color(rgb(0xaaaaaa))
                            .child(format!("Application ID: {id}"))
                            .child(action("discord-remove", "Remove").on_click(cx.listener(
                                |view, _, window, cx| {
                                    view.library.discord_application_id = None;
                                    view.save_preferences();
                                    view.open_discord_input(window, cx);
                                    cx.notify();
                                },
                            ))),
                    )
                });
        }
        let row = about_row(
            "Discord Rich Presence",
            "Create a Discord application and paste its public Application ID here.",
        )
        .gap(px(8.))
        .items_start()
        .child(
            action("discord-portal", "Open Discord Developer Portal")
                .on_click(|_, _, cx| cx.open_url("https://discord.com/developers/applications")),
        );
        let Some(input) = &self.discord_input else {
            return row;
        };
        let value = input.read(cx).value();
        let invalid = !value.is_empty() && discord_id(value).is_none();
        let focused = input.focus_handle(cx).is_focused(window);
        row.child(
            div()
                .w_full()
                .flex()
                .items_center()
                .gap(px(16.))
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .py(px(8.))
                        .border_b_1()
                        .border_color(rgb(if focused { 0xf1f1f1 } else { 0xaaaaaa }))
                        .child(input.clone()),
                )
                .child(
                    action("discord-save", "Save").on_click(
                        cx.listener(|view, _, window, cx| view.save_discord_id(window, cx)),
                    ),
                ),
        )
        .when(invalid, |row| {
            row.child(
                div()
                    .text_size(px(14.))
                    .text_color(rgb(0xff8983))
                    .child("Enter a 17–20 digit Application ID."),
            )
        })
    }

    pub(in crate::app) fn schedule_update_check(
        &mut self,
        delay: Duration,
        cx: &mut Context<Self>,
    ) {
        self.update_timer = Some(cx.spawn(async move |view, cx| {
            cx.background_executor().timer(delay).await;
            let _ = view.update(cx, |view, cx| {
                if view.library.check_updates
                    && view.update_install_kind.auto_check_supported()
                    && updates::auto_checks_enabled()
                {
                    view.check_for_updates(false, cx);
                }
            });
        }));
    }

    pub(in crate::app) fn check_for_updates(&mut self, manual: bool, cx: &mut Context<Self>) {
        self.check_for_updates_with(manual, updates::check_latest, cx);
    }

    pub(in crate::app) fn check_for_updates_with(
        &mut self,
        manual: bool,
        fetch: impl FnOnce() -> updates::CheckOutcome + Send + 'static,
        cx: &mut Context<Self>,
    ) {
        if matches!(self.update_status, UpdateStatus::Installing(_)) {
            return;
        }
        if let Some(mode) = &mut self.update_check_in_flight {
            if manual && *mode != crate::app::UpdateCheckMode::Manual {
                *mode = crate::app::UpdateCheckMode::Manual;
                self.update_status = UpdateStatus::Checking;
                self.update_dismissed = None;
                cx.notify();
            }
            return;
        }
        self.update_check_in_flight = Some(if manual {
            crate::app::UpdateCheckMode::Manual
        } else {
            crate::app::UpdateCheckMode::Automatic
        });
        if manual {
            self.update_status = UpdateStatus::Checking;
            self.update_dismissed = None;
            cx.notify();
        }
        let self_update = self.update_install_kind.supports_self_update();
        cx.spawn(async move |view, cx| {
            let (outcome, blocker) = cx
                .background_executor()
                .spawn(async move {
                    let outcome = fetch();
                    let available = matches!(outcome, updates::CheckOutcome::Available(_));
                    let blocker = (self_update && available)
                        .then(updates::install_blocker)
                        .flatten();
                    (outcome, blocker)
                })
                .await;
            let _ = view.update(cx, |view, cx| {
                let manual =
                    view.update_check_in_flight.take() == Some(crate::app::UpdateCheckMode::Manual);
                let mut auto_install = None;
                let retry_after = match outcome {
                    updates::CheckOutcome::UpToDate => {
                        view.update_failures = 0;
                        if !matches!(
                            view.update_status,
                            UpdateStatus::Installing(_) | UpdateStatus::ReadyToRestart(_)
                        ) {
                            view.update_status = UpdateStatus::UpToDate {
                                checked: updates::Version::current(),
                            };
                        }
                        None
                    }
                    updates::CheckOutcome::Available(release) => {
                        view.update_failures = 0;
                        let already_staged = matches!(
                            &view.update_status,
                            UpdateStatus::ReadyToRestart(installed) if release.version <= installed.version
                        ) || matches!(
                            &view.update_status,
                            UpdateStatus::Installing(installing) if release.version <= installing.version
                        );
                        let installer_required = view.update_install_kind.supports_self_update()
                            && view.library.installer_required_update == Some(release.version);
                        if !already_staged && installer_required {
                            let reason = match &view.update_status {
                                UpdateStatus::ManualRequired { release: failed, reason }
                                    if failed.version == release.version =>
                                {
                                    reason.clone()
                                }
                                _ => INSTALLER_REQUIRED_REASON.into(),
                            };
                            view.update_status = UpdateStatus::ManualRequired { release, reason };
                        } else if !already_staged && let Some(reason) = blocker {
                            view.update_status = UpdateStatus::ManualRequired { release, reason };
                        } else if !already_staged {
                            if view.library.auto_install_updates
                                && view.update_install_kind.supports_self_update()
                                && updates::auto_checks_enabled()
                            {
                                auto_install = Some(release.clone());
                            }
                            view.update_status = UpdateStatus::Available(release);
                        }
                        None
                    }
                    updates::CheckOutcome::Failed(error) => {
                        view.update_failures = view.update_failures.saturating_add(1);
                        if manual {
                            view.update_status = UpdateStatus::Failed(error.message);
                        }
                        error.retry_after
                    }
                };
                if let Some(release) = auto_install {
                    view.install_update(release, cx);
                }
                if view.library.check_updates
                    && view.update_install_kind.auto_check_supported()
                    && updates::auto_checks_enabled()
                {
                    let delay = updates::next_delay(view.update_failures, retry_after);
                    view.schedule_update_check(delay, cx);
                }
                cx.notify();
            });
        })
        .detach();
    }

    pub(in crate::app) fn install_update(
        &mut self,
        release: updates::ReleaseInfo,
        cx: &mut Context<Self>,
    ) {
        let version = release.version;
        self.install_update_with(release, move || updates::install_update(version), cx);
    }

    pub(in crate::app) fn install_update_with(
        &mut self,
        release: updates::ReleaseInfo,
        run_install: impl FnOnce() -> Result<(), updates::InstallFailure> + Send + 'static,
        cx: &mut Context<Self>,
    ) {
        if !self.update_install_kind.supports_self_update()
            || matches!(self.update_status, UpdateStatus::Installing(_))
        {
            return;
        }
        self.update_status = UpdateStatus::Installing(release.clone());
        cx.notify();
        cx.spawn(async move |view, cx| {
            let outcome = cx
                .background_executor()
                .spawn(async move { run_install() })
                .await;
            let _ = view.update(cx, |view, cx| {
                let installer_required = match &outcome {
                    Ok(()) => None,
                    Err(updates::InstallFailure::RuntimeUpgradeRequired(_)) => {
                        Some(release.version)
                    }
                    Err(updates::InstallFailure::Other(_)) => {
                        view.library.installer_required_update
                    }
                };
                if view.library.installer_required_update != installer_required {
                    view.library.installer_required_update = installer_required;
                    view.save_preferences();
                }
                match outcome {
                    Ok(()) => {
                        view.update_dismissed = None;
                        view.update_status = UpdateStatus::ReadyToRestart(release);
                    }
                    Err(failure) => {
                        view.update_status = UpdateStatus::ManualRequired {
                            release,
                            reason: failure.to_string(),
                        };
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    /// Offers the release page for an update whose copy didn't replace the app as it quit, and
    /// stops automatic installs from downloading that release again.
    pub(in crate::app) fn show_unfinished_update(&mut self, version: updates::Version) {
        self.library.installer_required_update = Some(version);
        self.save_preferences();
        self.update_status = UpdateStatus::ManualRequired {
            release: updates::ReleaseInfo {
                version,
                url: version.release_url(),
            },
            reason: INSTALLER_REQUIRED_REASON.into(),
        };
    }

    pub(in crate::app) fn restart_to_update(&mut self, cx: &mut Context<Self>) {
        #[cfg(target_os = "macos")]
        cx.restart();
        #[cfg(not(target_os = "macos"))]
        {
            let Some(binary) = updates::home_install_binary() else {
                return;
            };
            updates::request_relaunch(binary);
            cx.quit();
        }
    }

    pub(in crate::app) fn set_auto_install_updates(
        &mut self,
        enabled: bool,
        cx: &mut Context<Self>,
    ) {
        if self.library.auto_install_updates == enabled {
            return;
        }
        self.library.auto_install_updates = enabled;
        self.save_preferences();
        if enabled
            && self.update_install_kind.supports_self_update()
            && updates::auto_checks_enabled()
            && let UpdateStatus::Available(release) = &self.update_status
        {
            let release = release.clone();
            self.install_update(release, cx);
        }
        cx.notify();
    }

    pub(in crate::app) fn set_check_updates(&mut self, enabled: bool, cx: &mut Context<Self>) {
        if self.library.check_updates == enabled {
            return;
        }
        self.library.check_updates = enabled;
        self.save_preferences();
        if !enabled {
            self.update_timer = None;
        } else if self.update_install_kind.auto_check_supported() && updates::auto_checks_enabled()
        {
            let delay = if matches!(self.update_status, UpdateStatus::Idle) {
                updates::INITIAL_DELAY
            } else {
                updates::CHECK_INTERVAL
            };
            self.schedule_update_check(delay, cx);
        }
        cx.notify();
    }

    pub(in crate::app) fn focused_settings_category(
        &self,
        window: &Window,
    ) -> Option<SettingsSection> {
        SECTIONS
            .into_iter()
            .map(|(section, _)| section)
            .find(|section| self.settings_categories[*section as usize].is_focused(window))
    }

    /// Scrolls About the least that shows the row of its focused control and the whole ring.
    pub(super) fn reveal_about_control(&self, window: &Window) {
        let Some(control) = self
            .about_controls
            .iter()
            .position(|handle| handle.is_focused(window))
        else {
            return;
        };
        // Rows: version, Updates, the two toggles, Project website. The install toggle shows
        // only where the app can install updates itself.
        let self_update = self.update_install_kind.supports_self_update();
        let row = control + 1 - usize::from(control == 3 && !self_update);
        let scroll = &self.overlay_scroll;
        let Some(bounds) = scroll.bounds_for_item(row) else {
            return;
        };
        let bounds = bounds.dilate(FOCUS_RING);
        let view = scroll.bounds();
        let offset = scroll.offset();
        let (top, bottom) = (bounds.top() + offset.y, bounds.bottom() + offset.y);
        let shift = if top < view.top() {
            view.top() - top
        } else if bottom > view.bottom() {
            (view.bottom() - bottom).max(view.top() - top)
        } else {
            return;
        };
        scroll.set_offset(point(
            offset.x,
            (offset.y + shift).clamp(-scroll.max_offset().y, px(0.)),
        ));
    }

    /// Up and Down move focus round the category list without selecting, as on the web.
    pub(in crate::app) fn step_settings_category(
        &mut self,
        up: bool,
        from: SettingsSection,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let count = SECTIONS.len();
        let next = (from as usize + if up { count - 1 } else { 1 }) % count;
        self.settings_category_stop = Some(SECTIONS[next].0);
        window.focus(&self.settings_categories[next], cx);
        cx.notify();
    }

    /// Close a setting's choices and return focus to the field that opened them.
    pub(in crate::app) fn close_settings_menu(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let Some(Overlay::SettingChoices(_, opener, _)) = &mut self.overlay {
            return_focus(opener.take(), &self.overlay_focus, window, cx);
            self.overlay = Some(Overlay::Settings);
            cx.notify();
        }
    }

    pub(in crate::app) fn setting_row(
        &self,
        title: &'static str,
        kind: SettingMenu,
        cx: &Context<Self>,
    ) -> AnyElement {
        let (field_bounds, open) = match &self.overlay {
            Some(Overlay::SettingChoices(menu, _, bounds)) if *menu == kind => {
                (bounds.clone(), true)
            }
            _ => (Rc::default(), false),
        };
        let measured_bounds = field_bounds.clone();
        let value = match kind {
            SettingMenu::Speed => format!("{}×", f64::from(self.library.speed)),
            SettingMenu::AudioQuality => self.library.quality.label().to_owned(),
            SettingMenu::VideoQuality => self.library.video_quality.label().to_owned(),
        };
        settings_row()
            .flex()
            .items_center()
            .justify_between()
            .gap(px(20.))
            .child(div().min_w_0().text_size(px(16.)).child(title))
            .child(
                div()
                    .id(("setting-value", kind as usize))
                    .tab_index(0)
                    // The value and chevron touch the field's edges, so the usual ring sits
                    // 2px outside it instead of straddling the edge and covering them.
                    .focus_visible(|style| {
                        style.shadow(vec![
                            BoxShadow::new(px(0.), px(0.), self.theme.text).spread_radius(px(5.)),
                            BoxShadow::new(px(0.), px(0.), rgb(0x3ea6ff).into())
                                .spread_radius(px(4.)),
                            BoxShadow::new(px(0.), px(0.), rgb(DIALOG_SURFACE).into())
                                .spread_radius(px(2.)),
                        ])
                    })
                    .relative()
                    .flex_1()
                    .h(px(42.))
                    .min_w(px(100.))
                    .max_w(px(207.))
                    .py(px(8.))
                    .border_b_1()
                    .border_color(gpui::white().opacity(0.2))
                    .flex()
                    .items_center()
                    .justify_between()
                    .text_size(px(16.))
                    .cursor_pointer()
                    .child(
                        canvas(
                            move |bounds, window, _| {
                                if measured_bounds.replace(bounds) != bounds && open {
                                    window.request_animation_frame();
                                }
                            },
                            |_, _, _, _| {},
                        )
                        .absolute()
                        .inset_0(),
                    )
                    .child(value)
                    .child(icon("back", 18., self.theme.muted).with_transformation(
                        Transformation::rotate(Radians(-std::f32::consts::FRAC_PI_2)),
                    ))
                    .on_click(cx.listener(move |view, _, window, cx| {
                        view.overlay = Some(Overlay::SettingChoices(
                            kind,
                            window.focused(cx),
                            field_bounds.clone(),
                        ));
                        view.menu_scroll = ScrollHandle::new();
                        if let Some(index) = kind.selected_index(&view.library) {
                            view.menu_scroll.scroll_to_item(index);
                            window.focus(&view.settings_selection_focus, cx);
                        } else {
                            window.focus(&view.settings_focus, cx);
                        }
                        cx.notify();
                    })),
            )
            .into_any_element()
    }

    pub(in crate::app) fn settings_dialog(
        &self,
        window: &Window,
        cx: &Context<Self>,
    ) -> AnyElement {
        // Below 616px the web shows either the list of sections or one section.
        let phone = window.viewport_size().width < px(616.);
        let listed = phone && self.settings_listed;
        let mut categories = div()
            .when(phone, |list| list.flex_1())
            .when(!phone, |list| list.w(px(234.)));
        for (section, label) in SECTIONS {
            let selected = !phone && self.settings_section == section;
            categories = categories.child(
                div()
                    .id(("settings-category", section as usize))
                    .track_focus(&self.settings_categories[section as usize])
                    // The web marks a focused category with a fill and no ring, and leaves
                    // the selected one as it is.
                    .when(!selected, |row| {
                        row.focus_visible(|style| style.bg(rgb(0x555555)))
                    })
                    .h(px(48.))
                    .px(px(16.))
                    .flex()
                    .items_center()
                    .text_size(px(14.))
                    .cursor_pointer()
                    .when(selected, |row| {
                        row.bg(rgb(0x4e4e4e)).font_weight(FontWeight::BOLD)
                    })
                    .child(label)
                    .when(phone, |row| {
                        row.justify_between()
                            .child(icon("forward", 24., self.theme.text))
                    })
                    .on_click(cx.listener(move |view, _, _, cx| {
                        view.settings_section = section;
                        view.settings_category_stop = None;
                        view.settings_listed = false;
                        view.overlay = Some(Overlay::Settings);
                        cx.notify();
                    })),
            );
        }
        let mut content = div()
            .id("settings-content")
            .flex_1()
            .min_w_0()
            .h_full()
            .overflow_y_scroll()
            .track_scroll(&self.overlay_scroll)
            .when(phone, |content| content.p(px(16.)))
            .when(!phone, |content| {
                content
                    .border_l_1()
                    .border_color(rgb(0x4e4e4e))
                    .pl(px(48.))
                    .pr(px(24.))
                    .py(px(24.))
            });
        match self.settings_section {
            SettingsSection::General => {
                content = content
                    .child(
                        settings_row().child(labeled_toggle(
                            "Don't play music videos",
                            toggle_switch("audio-only-setting", !self.library.video, self.theme)
                                .on_click(cx.listener(|view, _, _, cx| {
                                    view.set_video_mode(!view.library.video, cx)
                                })),
                        )),
                    )
                    .child(self.discord_setting(window, cx));
            }
            SettingsSection::Playback => {
                content = content
                    .child(self.setting_row("Audio quality", SettingMenu::AudioQuality, cx))
                    .child(self.setting_row("Video quality", SettingMenu::VideoQuality, cx))
                    .child(self.setting_row("Playback speed", SettingMenu::Speed, cx));
            }
            SettingsSection::About => {
                enum AboutUpdateAction {
                    Check,
                    Busy,
                    Install(updates::ReleaseInfo),
                    OpenUrl(String),
                    Restart,
                }
                let self_update = self.update_install_kind.supports_self_update();
                let (update_summary, action_label, update_action) = match &self.update_status {
                    UpdateStatus::Idle => (
                        if self.update_install_kind == InstallKind::Development {
                            "Automatic checks are paused on development builds.".into()
                        } else {
                            "Check GitHub Releases for newer versions.".into()
                        },
                        "Check for updates",
                        AboutUpdateAction::Check,
                    ),
                    UpdateStatus::Checking => (
                        "Checking for updates…".into(),
                        "Checking…",
                        AboutUpdateAction::Busy,
                    ),
                    UpdateStatus::UpToDate { checked } => (
                        format!("Up to date (version {checked})."),
                        "Check for updates",
                        AboutUpdateAction::Check,
                    ),
                    UpdateStatus::Available(release) => {
                        if self_update {
                            (
                                format!("Version {} is available.", release.version),
                                "Install update",
                                AboutUpdateAction::Install(release.clone()),
                            )
                        } else {
                            (
                                format!("Version {} is available.", release.version),
                                "Open release",
                                AboutUpdateAction::OpenUrl(release.url.clone()),
                            )
                        }
                    }
                    UpdateStatus::Installing(release) => (
                        format!("Installing version {}…", release.version),
                        "Installing…",
                        AboutUpdateAction::Busy,
                    ),
                    UpdateStatus::ReadyToRestart(release) => (
                        format!(
                            "Version {} is installed. Restart to apply.",
                            release.version
                        ),
                        "Restart to update",
                        AboutUpdateAction::Restart,
                    ),
                    UpdateStatus::ManualRequired { release, .. } => (
                        format!("Version {} couldn't be installed.", release.version),
                        "Open release",
                        AboutUpdateAction::OpenUrl(release.url.clone()),
                    ),
                    UpdateStatus::Failed(message) => (
                        message.clone(),
                        "Check for updates",
                        AboutUpdateAction::Check,
                    ),
                };
                let failure_reason = match &self.update_status {
                    UpdateStatus::ManualRequired { reason, .. } => Some(reason.clone()),
                    _ => None,
                };
                let busy = matches!(update_action, AboutUpdateAction::Busy);
                let action = div()
                    .id("update-action")
                    .track_focus(&self.about_controls[0])
                    .keyboard_control_on(self.theme, rgb(DIALOG_SURFACE))
                    .flex_shrink_0()
                    .px(px(12.))
                    .py(px(6.))
                    .rounded(px(3.))
                    .text_size(px(14.))
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(if busy { rgb(0x909090) } else { rgb(0x3ea6ff) })
                    .when(!busy, |control| {
                        control
                            .cursor_pointer()
                            .hover(|style| style.bg(gpui::white().opacity(0.08)))
                            .on_click(cx.listener(move |view, _, _, cx| match &update_action {
                                AboutUpdateAction::Check => view.check_for_updates(true, cx),
                                AboutUpdateAction::Install(release) => {
                                    view.install_update(release.clone(), cx);
                                }
                                AboutUpdateAction::OpenUrl(url) => cx.open_url(url),
                                AboutUpdateAction::Restart => view.restart_to_update(cx),
                                AboutUpdateAction::Busy => {}
                            }))
                    })
                    .child(action_label);
                let update_row = settings_row();
                #[cfg(all(test, unix))]
                let update_row = crate::app::native_tests::layout::observe_update_row(update_row);
                content = content
                    .child(about_row(
                        "YouTube Music",
                        format!("Version {}", env!("CARGO_PKG_VERSION")),
                    ))
                    .child(
                        update_row
                            .flex()
                            .items_center()
                            .justify_between()
                            .gap(px(20.))
                            .child(
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    .flex()
                                    .flex_col()
                                    .gap(px(2.))
                                    .child(
                                        div()
                                            .text_size(px(16.))
                                            .line_height(px(19.))
                                            .child("Updates"),
                                    )
                                    .child(
                                        div()
                                            .text_size(px(14.))
                                            .line_height(px(19.6))
                                            .text_color(rgb(0xaaaaaa))
                                            .child(update_summary)
                                            .children(failure_reason),
                                    ),
                            )
                            .child(action),
                    )
                    .child(
                        settings_row()
                            .flex()
                            .items_center()
                            .justify_between()
                            .gap(px(20.))
                            .child(
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    .text_size(px(16.))
                                    .child("Check for updates automatically"),
                            )
                            .child(
                                toggle_switch(
                                    "auto-check-updates-setting",
                                    self.library.check_updates,
                                    self.theme,
                                )
                                .track_focus(&self.about_controls[1])
                                .on_click(cx.listener(
                                    |view, _, _, cx| {
                                        view.set_check_updates(!view.library.check_updates, cx)
                                    },
                                )),
                            ),
                    )
                    .when(self_update, |content| {
                        content.child(
                            settings_row()
                                .flex()
                                .items_center()
                                .justify_between()
                                .gap(px(20.))
                                .child(
                                    div()
                                        .flex_1()
                                        .min_w_0()
                                        .text_size(px(16.))
                                        .child("Install updates automatically"),
                                )
                                .child(
                                    toggle_switch(
                                        "auto-install-updates-setting",
                                        self.library.auto_install_updates,
                                        self.theme,
                                    )
                                    .track_focus(&self.about_controls[2])
                                    .on_click(cx.listener(
                                        |view, _, _, cx| {
                                            view.set_auto_install_updates(
                                                !view.library.auto_install_updates,
                                                cx,
                                            )
                                        },
                                    )),
                                ),
                        )
                    })
                    .child(
                        about_row("Project website", "github.com/AksharP5/yt-music-gpui")
                            .id("music-project")
                            .track_focus(&self.about_controls[3])
                            .keyboard_control_on(self.theme, rgb(DIALOG_SURFACE))
                            .cursor_pointer()
                            .on_click(|_, _, cx| {
                                cx.open_url("https://github.com/AksharP5/yt-music-gpui")
                            }),
                    );
            }
        }
        let viewport = window.viewport_size();
        // The web's sizes include its 1px border.
        let width = px(if viewport.width >= px(936.) {
            902.
        } else {
            570.
        })
        .min(viewport.width - px(46.));
        let body = overlay_surface()
            .w(width)
            .h(px(585.))
            .max_h(viewport.height - self.dialog_margin(viewport, width, px(24.)) * 2.)
            .flex()
            .flex_col()
            .rounded(px(3.))
            .bg(rgb(DIALOG_SURFACE))
            .border_1()
            .border_color(gpui::white().opacity(0.1))
            .shadow(super::dialog_shadow())
            .child(
                div()
                    .px(px(24.))
                    .py(px(19.))
                    .border_b_1()
                    .border_color(gpui::white().opacity(0.1))
                    .flex()
                    .items_center()
                    .justify_between()
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap(px(16.))
                            .when(phone && !listed, |heading| {
                                heading.child(
                                    button("settings-back", "back", "Back", self.theme)
                                        .size(px(24.))
                                        .on_click(cx.listener(|view, _, _, cx| {
                                            view.settings_listed = true;
                                            cx.notify();
                                        })),
                                )
                            })
                            .child(div().text_size(px(20.)).line_height(px(24.)).child(
                                if phone && !listed {
                                    SECTIONS
                                        .iter()
                                        .find(|(section, _)| *section == self.settings_section)
                                        .map_or("Settings", |(_, label)| label)
                                } else {
                                    "Settings"
                                },
                            )),
                    )
                    .child(
                        self.dialog_dismiss("close-settings", gpui::white().opacity(0.5), cx)
                            .size(px(24.)),
                    ),
            )
            .child({
                let panes = div();
                #[cfg(all(test, unix))]
                let panes = crate::app::native_tests::layout::observe_settings_panes(panes);
                panes
                    .flex_1()
                    .min_h_0()
                    .flex()
                    .when(!phone || listed, |body| body.child(categories))
                    .when(!listed, |body| body.child(content))
            });
        let mut overlay = div()
            .absolute()
            .inset_0()
            .child(self.backdrop(body.into_any_element(), cx));
        if let Some(Overlay::SettingChoices(kind, _, ref field)) = self.overlay {
            let field = field.get();
            let selected = kind.selected_index(&self.library);
            let choices = match kind {
                SettingMenu::Speed => PlaybackSpeed::ALL
                    .map(|speed| format!("{}×", f64::from(speed)))
                    .to_vec(),
                SettingMenu::AudioQuality => AudioQuality::ALL
                    .map(|quality| quality.label().to_owned())
                    .to_vec(),
                SettingMenu::VideoQuality => VideoQuality::ALL
                    .map(|quality| quality.label().to_owned())
                    .to_vec(),
            };
            let margin = px(24.);
            let menu = div()
                .id("settings-options")
                .track_focus(&self.settings_focus)
                .tab_group()
                .tab_stop(false)
                .w(field.size.width)
                // Every choice shows when the window has room; a short window scrolls them.
                .max_h(window.viewport_size().height - margin * 2.)
                .overflow_y_scroll()
                .track_scroll(&self.menu_scroll)
                .bg(rgb(0x4e4e4e))
                // The web's CSS blurs, halved to GPUI's Gaussian sigma.
                .shadow(vec![
                    BoxShadow::new(px(0.), px(2.), gpui::black().opacity(0.14)).blur_radius(px(1.)),
                    BoxShadow::new(px(0.), px(1.), gpui::black().opacity(0.12))
                        .blur_radius(px(2.5)),
                    BoxShadow::new(px(0.), px(3.), gpui::black().opacity(0.2))
                        .blur_radius(px(0.5))
                        .spread_radius(px(-2.)),
                ])
                .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                .children(choices.into_iter().enumerate().map(|(index, label)| {
                    div()
                        .id(("setting-option", index))
                        .tab_index(0)
                        // The web fills the focused option, the current one when the list
                        // opens by mouse or key, and leaves a hovered one clear.
                        .focus(|row| row.bg(rgb(0x636363)))
                        .px(px(16.))
                        .h(px(48.))
                        .flex()
                        .items_center()
                        .text_size(px(16.))
                        .cursor_pointer()
                        .when(selected == Some(index), |row| {
                            row.track_focus(&self.settings_selection_focus)
                                .font_weight(FontWeight::BOLD)
                        })
                        .child(label)
                        .on_click(cx.listener(move |view, _, window, cx| {
                            view.close_settings_menu(window, cx);
                            match kind {
                                SettingMenu::Speed => {
                                    let speed = PlaybackSpeed::ALL[index];
                                    view.library.speed = speed;
                                    view.player_command(|player| player.set_speed(speed));
                                    view.save_preferences();
                                    cx.notify();
                                }
                                SettingMenu::AudioQuality => {
                                    view.set_audio_quality(AudioQuality::ALL[index], cx)
                                }
                                SettingMenu::VideoQuality => {
                                    view.set_video_quality(VideoQuality::ALL[index], cx)
                                }
                            }
                        }))
                }));
            overlay = overlay.child(self.anchored_menu(
                point(field.left(), field.top() - px(4.)),
                margin,
                menu,
                Self::close_settings_menu,
                cx,
            ));
        }
        overlay.into_any_element()
    }
}

#[cfg(test)]
mod tests {
    use super::{NonZeroU64, discord_id};

    #[test]
    fn only_a_complete_numeric_discord_application_id_can_be_saved() {
        assert_eq!(
            discord_id(" 1000000000000000000\n"),
            NonZeroU64::new(1_000_000_000_000_000_000)
        );
        for invalid in [
            "",
            "123",
            "0000000000000000000",
            "123456789012345678x",
            "99999999999999999999",
        ] {
            assert_eq!(discord_id(invalid), None);
        }
    }
}
