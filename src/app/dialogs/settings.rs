//! Settings sections, controls, and selection menus.

use super::{super::*, overlay_surface};
use crate::{app::playback::sleep::SleepChoice, catalog::temporary_failure};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(in crate::app) enum SettingsSection {
    General,
    Playback,
    Privacy,
    About,
}
#[derive(Clone, Copy, PartialEq, Eq)]
pub(in crate::app) enum SettingMenu {
    Location,
    Speed,
    PodcastSpeed,
    AudioDevice,
    AudioQuality,
    Equalizer,
    VideoQuality,
    SleepTimer,
}

#[derive(Clone, PartialEq)]
enum SettingChoice {
    /// `None` lets the account or the IP address decide.
    Location(Option<Location>),
    Speed(PlaybackSpeed),
    /// `None` follows the general playback speed.
    PodcastSpeed(Option<PlaybackSpeed>),
    /// `None` follows the system's default output.
    AudioDevice(Option<AudioDevice>),
    AudioQuality(AudioQuality),
    Equalizer(Equalizer),
    VideoQuality(VideoQuality),
    SleepTimer(SleepChoice),
}

const DIALOG_SURFACE: u32 = 0x333333;
const CHOICE_HEIGHT: Pixels = px(48.);
/// The long list of countries scrolls in a short menu, its choice in the middle, as on the web.
const LOCATIONS_HEIGHT: Pixels = px(320.);
/// A release is remembered only when its copy couldn't replace the app.
const INSTALLER_REQUIRED_REASON: &str =
    "The new version couldn't replace this app, which is unchanged. Update from the release page.";

pub(in crate::app) const SECTIONS: [(SettingsSection, &str); 4] = [
    (SettingsSection::General, "General"),
    (SettingsSection::Playback, "Playback"),
    (SettingsSection::Privacy, "Privacy & data"),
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
        .child(toggle.aria_label(label))
}

fn summary(text: impl Into<SharedString>) -> Div {
    div()
        .text_size(px(14.))
        .line_height(px(19.6))
        .text_color(rgb(0xaaaaaa))
        .child(text.into())
}

fn described_toggle(label: &'static str, description: &'static str, toggle: Stateful<Div>) -> Div {
    div()
        .flex()
        .flex_col()
        .gap(px(7.))
        .pb(px(2.))
        .child(labeled_toggle(label, toggle.aria_description(description)).h(px(22.)))
        .child(summary(description))
}

fn title_text(title: &'static str) -> Div {
    div().text_size(px(16.)).line_height(px(19.)).child(title)
}

fn about_row(title: &'static str, text: impl Into<SharedString>) -> Div {
    settings_row()
        .flex()
        .flex_col()
        .gap(px(2.))
        .child(title_text(title))
        .child(summary(text))
}

fn toggle_switch(id: &'static str, checked: bool, theme: Theme) -> Stateful<Div> {
    div()
        .id(id)
        .role(Role::Switch)
        .aria_toggled(checked.into())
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

impl Music {
    fn setting_choices(&self, menu: SettingMenu) -> (Vec<SettingChoice>, Option<usize>) {
        let choices = match menu {
            SettingMenu::Location => std::iter::once(None)
                .chain(LOCATIONS.map(Some))
                .map(SettingChoice::Location)
                .collect(),
            SettingMenu::Speed => PlaybackSpeed::ALL.map(SettingChoice::Speed).to_vec(),
            SettingMenu::PodcastSpeed => std::iter::once(None)
                .chain(PlaybackSpeed::ALL.map(Some))
                .map(SettingChoice::PodcastSpeed)
                .collect(),
            SettingMenu::AudioDevice => {
                // A chosen output that is disconnected stays on the list, as it is used again
                // once it is back.
                let chosen = self
                    .library
                    .audio_device
                    .iter()
                    .filter(|device| !self.audio_device_connected(device));
                std::iter::once(None)
                    .chain(self.audio_devices.iter().chain(chosen).cloned().map(Some))
                    .map(SettingChoice::AudioDevice)
                    .collect()
            }
            SettingMenu::AudioQuality => {
                AudioQuality::ALL.map(SettingChoice::AudioQuality).to_vec()
            }
            SettingMenu::Equalizer => Equalizer::ALL.map(SettingChoice::Equalizer).to_vec(),
            SettingMenu::VideoQuality => {
                VideoQuality::ALL.map(SettingChoice::VideoQuality).to_vec()
            }
            SettingMenu::SleepTimer => SleepChoice::ALL.map(SettingChoice::SleepTimer).to_vec(),
        };
        // A speed set over MPRIS may not be on the list.
        let current = self.current_setting(menu);
        let selected = choices.iter().position(|choice| *choice == current);
        (choices, selected)
    }

    fn current_setting(&self, menu: SettingMenu) -> SettingChoice {
        match menu {
            SettingMenu::Location => SettingChoice::Location(self.library.location),
            SettingMenu::Speed => SettingChoice::Speed(self.library.speed),
            SettingMenu::PodcastSpeed => SettingChoice::PodcastSpeed(self.library.podcast_speed),
            SettingMenu::AudioDevice => {
                SettingChoice::AudioDevice(self.library.audio_device.clone())
            }
            SettingMenu::AudioQuality => SettingChoice::AudioQuality(self.library.quality),
            SettingMenu::Equalizer => SettingChoice::Equalizer(self.library.equalizer),
            SettingMenu::VideoQuality => SettingChoice::VideoQuality(self.library.video_quality),
            SettingMenu::SleepTimer => SettingChoice::SleepTimer(self.sleep_choice()),
        }
    }

    fn setting_label(&self, choice: &SettingChoice) -> String {
        match choice {
            SettingChoice::Location(None) => "Automatic".into(),
            SettingChoice::Location(Some(location)) => location.name.into(),
            SettingChoice::Speed(speed) => format!("{}×", f64::from(*speed)),
            SettingChoice::PodcastSpeed(None) => "Same as playback speed".into(),
            SettingChoice::PodcastSpeed(Some(speed)) => format!("{}×", f64::from(*speed)),
            SettingChoice::AudioDevice(None) => "System default".into(),
            SettingChoice::AudioDevice(Some(device))
                if self.audio_devices.is_empty() || self.audio_device_connected(device) =>
            {
                device.description.clone()
            }
            SettingChoice::AudioDevice(Some(device)) => {
                format!("{} (disconnected)", device.description)
            }
            SettingChoice::AudioQuality(quality) => quality.label().into(),
            SettingChoice::Equalizer(equalizer) => equalizer.label().into(),
            SettingChoice::VideoQuality(quality) => quality.label().into(),
            SettingChoice::SleepTimer(choice) => choice.label(),
        }
    }

    fn choose_setting(&mut self, choice: SettingChoice, cx: &mut Context<Self>) {
        match choice {
            SettingChoice::Location(location) if location == self.library.location => {}
            SettingChoice::Location(location) => {
                self.library.location = location;
                self.save_preferences();
                self.apply_content_settings(cx);
            }
            SettingChoice::Speed(speed) => self.set_playback_speed(speed, cx),
            SettingChoice::PodcastSpeed(speed) => self.set_podcast_speed(speed, cx),
            SettingChoice::AudioDevice(device) => self.set_audio_device(device, cx),
            SettingChoice::AudioQuality(quality) => self.set_audio_quality(quality, cx),
            SettingChoice::Equalizer(equalizer) => self.set_equalizer(equalizer, cx),
            SettingChoice::VideoQuality(quality) => self.set_video_quality(quality, cx),
            SettingChoice::SleepTimer(choice) => self.set_sleep_timer(choice, cx),
        }
    }

    pub(in crate::app) fn schedule_update_check(
        &mut self,
        delay: Duration,
        cx: &mut Context<Self>,
    ) {
        if !self.library.check_updates
            || !self.update_install_kind.auto_check_supported()
            || matches!(self.update_status, UpdateStatus::Installing(_))
        {
            return;
        }
        self.update_timer = Some(cx.spawn(async move |view, cx| {
            cx.background_executor().timer(delay).await;
            let _ = view.update(cx, |view, cx| {
                if updates::auto_checks_enabled() {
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
            if manual
                && *mode != crate::app::UpdateCheckMode::Manual
                && !matches!(self.update_status, UpdateStatus::ReadyToRestart(_))
            {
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
        if manual && !matches!(self.update_status, UpdateStatus::ReadyToRestart(_)) {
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
                let supports_self_update = view.update_install_kind.supports_self_update();
                let transition = apply_update_check_outcome(
                    &mut view.update_status,
                    &mut view.update_failures,
                    outcome,
                    blocker,
                    UpdateCheckContext {
                        manual,
                        supports_self_update,
                        installer_required_update: view.library.installer_required_update,
                        failed_update: view.library.failed_update,
                        auto_install_enabled: view.library.auto_install_updates
                            && supports_self_update
                            && updates::auto_checks_enabled(),
                    },
                );
                if let Some(release) = transition.auto_install {
                    view.install_update(release, cx);
                } else {
                    let delay = updates::next_delay(view.update_failures, transition.retry_after);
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
        run_install: impl FnOnce() -> anyhow::Result<()> + Send + 'static,
        cx: &mut Context<Self>,
    ) {
        if !self.update_install_kind.supports_self_update()
            || matches!(self.update_status, UpdateStatus::Installing(_))
        {
            return;
        }
        // A check that falls due during the install would be skipped. Schedule
        // its replacement once we know whether the download needs a retry.
        self.update_timer = None;
        self.update_status = UpdateStatus::Installing(release.clone());
        cx.notify();
        cx.spawn(async move |view, cx| {
            let outcome = cx
                .background_executor()
                .spawn(async move { run_install() })
                .await;
            let _ = view.update(cx, |view, cx| {
                match outcome {
                    Ok(()) => {
                        if view.library.installer_required_update.is_some()
                            || view.library.failed_update.is_some()
                        {
                            view.library.installer_required_update = None;
                            view.library.failed_update = None;
                            view.save_preferences();
                        }
                        view.update_dismissed = None;
                        view.update_status = UpdateStatus::ReadyToRestart(release);
                        view.update_failures = 0;
                    }
                    Err(failure) => {
                        eprintln!("Could not install the update: {failure:#}");
                        let refused = failure
                            .chain()
                            .find_map(|cause| cause.downcast_ref::<reqwest::Error>()?.status());
                        // GitHub answers 403 to an address that sent too many requests in an hour.
                        let retry = temporary_failure(&failure)
                            || refused == Some(reqwest::StatusCode::FORBIDDEN);
                        if !retry
                            && refused.is_none()
                            && view.library.failed_update != Some(release.version)
                        {
                            view.library.failed_update = Some(release.version);
                            view.save_preferences();
                        }
                        view.update_failures = if retry && view.library.auto_install_updates {
                            view.update_failures.saturating_add(1)
                        } else {
                            0
                        };
                        view.update_status = UpdateStatus::ManualRequired {
                            release,
                            reason: failure.to_string(),
                            retry,
                        };
                    }
                }
                view.schedule_update_check(updates::next_delay(view.update_failures, None), cx);
                cx.notify();
            });
        })
        .detach();
    }

    /// Offers the release page for an update whose copy didn't replace the app as it quit, and
    /// stops automatic installs from downloading that release again.
    pub(in crate::app) fn show_unfinished_update(&mut self, version: updates::Version) {
        if self.library.installer_required_update != Some(version) {
            self.library.installer_required_update = Some(version);
            self.save_preferences();
        }
        self.update_status = UpdateStatus::ManualRequired {
            release: updates::ReleaseInfo {
                version,
                url: version.release_url(),
            },
            reason: INSTALLER_REQUIRED_REASON.into(),
            retry: false,
        };
    }

    pub(in crate::app) fn restart_to_update(&mut self, cx: &mut Context<Self>) {
        #[cfg(target_os = "macos")]
        cx.restart();
        #[cfg(not(target_os = "macos"))]
        {
            let Some(binary) = updates::restart_binary() else {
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
        } else {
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

    pub(super) fn focus_setting(&mut self, tab_index: usize, focus: &FocusHandle) {
        // Dismiss and either Back or the section list precede the controls.
        // Only the version at the top of About has no tab stop.
        let row = tab_index
            .checked_sub(2)
            .map(|control| control + usize::from(self.settings_section == SettingsSection::About));
        if let Some(overlay) = &mut self.overlay {
            overlay.focused_setting = row.map(|row| (focus.downgrade(), row));
        }
        // When tiling leaves room for one pane, keep the one with focus.
        if let Some(row) = row {
            self.settings_listed = false;
            Self::reveal_setting(&self.overlay_scroll, row);
        } else if self.settings_categories.contains(focus) {
            self.settings_listed = true;
        }
    }

    fn focused_setting(&self, window: &Window) -> Option<usize> {
        let overlay = self.overlay.as_ref()?;
        let (handle, row) = overlay.focused_setting.as_ref()?;
        let focus = handle.upgrade()?;
        let focused = match &overlay.kind {
            Overlay::SettingChoices(_, opener, _) | Overlay::ClearHistory(opener) => {
                opener.as_ref() == Some(&focus)
            }
            _ => focus.is_focused(window),
        };
        focused.then_some(*row)
    }

    // Reflow can push a focused row out of view when earlier labels wrap.
    // Respect a manual scroll that already moved the row out of sight.
    fn settings_list(scroll: &ScrollHandle, focused: Option<usize>) -> Div {
        let previous = scroll.bounds();
        let visible = focused.filter(|&row| {
            scroll
                .bounds_for_item(row)
                .is_some_and(|item| (item + scroll.offset()).intersects(&previous))
        });
        div().when_some(visible, |list, row| {
            let scroll = scroll.clone();
            list.on_children_prepainted(move |_, window, _| {
                if scroll.bounds().size != previous.size && Self::reveal_setting(&scroll, row) {
                    window.request_animation_frame();
                }
            })
        })
    }

    fn reveal_setting(scroll: &ScrollHandle, row: usize) -> bool {
        let Some(bounds) = scroll.bounds_for_item(row) else {
            return false;
        };
        reveal_in_column(scroll, bounds.dilate(FOCUS_RING) + scroll.offset())
    }

    /// An About row that opens `url` in the browser, the `control`th About tab stop.
    fn link_row(
        &self,
        row: Div,
        label: &'static str,
        url: &'static str,
        control: usize,
    ) -> Stateful<Div> {
        row.id(label)
            .role(Role::Link)
            .aria_label(label)
            .track_focus(&self.about_controls[control])
            .keyboard_control_on(self.theme, rgb(DIALOG_SURFACE))
            .cursor_pointer()
            .on_click(move |_, _, cx| cx.open_url(url))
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
        self.settings_listed = true;
        self.settings_category_stop = Some(SECTIONS[next].0);
        window.focus(&self.settings_categories[next], cx);
        cx.notify();
    }

    /// Close a setting's choices or confirmation and return focus to the control that
    /// opened them.
    pub(in crate::app) fn close_settings_menu(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let Some(overlay) = &mut self.overlay
            && let Overlay::SettingChoices(_, opener, _) | Overlay::ClearHistory(opener) =
                &mut overlay.kind
        {
            return_focus(opener.take(), &self.overlay_focus, window, cx);
            overlay.kind = Overlay::Settings;
            cx.notify();
        }
    }

    pub(in crate::app) fn setting_row(
        &self,
        title: &'static str,
        kind: SettingMenu,
        cx: &Context<Self>,
    ) -> AnyElement {
        let (field_bounds, open) = match self.overlay_kind() {
            Some(Overlay::SettingChoices(menu, _, bounds)) if *menu == kind => {
                (bounds.clone(), true)
            }
            _ => (Rc::default(), false),
        };
        let measured_bounds = field_bounds.clone();
        let value = match kind {
            SettingMenu::SleepTimer => self.sleep_label(),
            _ => self.setting_label(&self.current_setting(kind)),
        };
        let open_choices = Rc::new(
            move |view: &mut Self, window: &mut Window, cx: &mut Context<Self>| {
                let (_, selected) = view.setting_choices(kind);
                if let Some(overlay) = &mut view.overlay {
                    overlay.focused_scroll_item = selected;
                    overlay.kind =
                        Overlay::SettingChoices(kind, window.focused(cx), field_bounds.clone());
                }
                view.settings_listed = false;
                view.menu_scroll = ScrollHandle::new();
                if kind == SettingMenu::AudioDevice {
                    view.player_command(Player::watch_audio_devices);
                }
                if selected.is_some() {
                    window.focus(&view.settings_selection_focus, cx);
                } else {
                    window.focus(&view.settings_focus, cx);
                }
                cx.notify();
            },
        );
        settings_row()
            .flex()
            .items_center()
            .justify_between()
            .gap(px(20.))
            .child(div().min_w_0().text_size(px(16.)).child(title))
            .child(
                div()
                    .id(("setting-value", kind as usize))
                    .role(Role::ComboBox)
                    .aria_label(title)
                    .aria_value(value.clone())
                    .aria_expanded(open)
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
                    .h(px(27.))
                    .mt(px(7.))
                    .mb(px(8.))
                    .min_w(px(100.))
                    .max_w(px(207.))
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
                    .child(div().flex_1().min_w_0().one_line().child(value))
                    .child(icon("back", 24., self.theme.muted).with_transformation(
                        Transformation::rotate(Radians(-std::f32::consts::FRAC_PI_2)),
                    ))
                    .on_click(cx.listener({
                        let open = open_choices.clone();
                        move |view, _, window, cx| open(view, window, cx)
                    }))
                    // Windows offers a list box's button as Expand and Collapse, not Invoke.
                    .on_a11y_action(
                        AccessibleAction::Expand,
                        assistive_press(cx, move |view, window, cx| open_choices(view, window, cx)),
                    )
                    .on_a11y_action(
                        AccessibleAction::Collapse,
                        assistive_press(cx, Self::close_settings_menu),
                    ),
            )
            .into_any_element()
    }

    /// music.youtube.com's confirmation before it clears a guest's watch history.
    fn clear_history_dialog(&self, window: &Window, cx: &Context<Self>) -> Stateful<Div> {
        overlay_surface()
            .id("clear-history-dialog")
            .role(Role::AlertDialog)
            .aria_label("Clear watch history?")
            .track_focus(&self.settings_focus)
            .w(px(690.).min(window.viewport_size().width - px(46.)))
            .flex()
            .flex_col()
            .rounded(px(12.))
            .bg(rgb(super::CONFIRM_BACKGROUND))
            .border_1()
            .border_color(rgb(0x4e4e4e))
            .shadow(super::dialog_shadow())
            .child(
                div()
                    .p(px(24.))
                    .pb(px(0.))
                    .flex()
                    .flex_col()
                    .gap(px(20.))
                    .child(
                        div()
                            .text_size(px(20.))
                            .line_height(px(28.))
                            .font_weight(FontWeight::BOLD)
                            .text_color(rgb(0xf1f1f1))
                            .child("Clear watch history?"),
                    )
                    .child(
                        div()
                            .text_size(px(14.))
                            .line_height(px(20.))
                            .text_color(rgb(0xaaaaaa))
                            .child(text!(
                                "Your watch history will be cleared from this device."
                            )),
                    ),
            )
            .child(
                div()
                    .mt(px(32.))
                    .p(px(8.))
                    .flex()
                    .justify_end()
                    .gap(px(8.))
                    .child(
                        self.confirm_button("cancel-clear-history", "Cancel", 0xf1f1f1)
                            .track_focus(&self.settings_selection_focus)
                            .on_click(cx.listener(|view, _, window, cx| {
                                view.close_settings_menu(window, cx)
                            })),
                    )
                    .child(
                        self.confirm_button(
                            "confirm-clear-history",
                            "Clear watch history",
                            0x3ea6ff,
                        )
                        .on_click(cx.listener(|view, _, window, cx| {
                            view.library.recent = Default::default();
                            view.save();
                            if view.route == Route::Recent {
                                view.reload_current_page(cx);
                            }
                            view.close_settings_menu(window, cx);
                        })),
                    ),
            )
    }

    pub(in crate::app) fn settings_list_only(&self) -> bool {
        self.mobile_layout && self.settings_listed
    }

    pub(in crate::app) fn settings_dialog(
        &self,
        window: &Window,
        cx: &Context<Self>,
    ) -> AnyElement {
        // Below 616px the web shows either the list of sections or one section.
        let phone = self.mobile_layout;
        let listed = self.settings_list_only();
        let mut categories = div()
            .flex()
            .flex_col()
            .when(phone, |list| list.flex_1())
            .when(!phone, |list| list.w(px(234.)));
        for (section, label) in SECTIONS {
            let selected = !phone && self.settings_section == section;
            categories = categories.child(
                div()
                    .id(("settings-category", section as usize))
                    .role(Role::Tab)
                    .aria_label(label)
                    .aria_selected(selected)
                    .track_focus(&self.settings_categories[section as usize])
                    .inset_keyboard_control(self.theme)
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
                        if view.settings_section != section {
                            view.overlay_scroll.set_offset(Point::default());
                            view.settings_section = section;
                        }
                        view.settings_category_stop = None;
                        view.settings_listed = false;
                        if let Some(overlay) = &mut view.overlay {
                            overlay.kind = Overlay::Settings;
                        }
                        cx.notify();
                    })),
            );
        }
        let mut content = Self::settings_list(&self.overlay_scroll, self.focused_setting(window))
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
                    .child(settings_row().child(described_toggle(
                        "Restricted Mode",
                        "Hides songs and videos with potentially mature content. No filter is 100% accurate.",
                        toggle_switch("restricted-mode", self.library.restricted_mode, self.theme)
                            .on_click(cx.listener(|view, _, _, cx| {
                                view.library.restricted_mode = !view.library.restricted_mode;
                                view.save_preferences();
                                view.apply_content_settings(cx);
                            })),
                    )))
                    .child(self.setting_row("Location", SettingMenu::Location, cx))
                    .child(
                        settings_row().child(labeled_toggle(
                            "Don't play music videos",
                            toggle_switch("audio-only-setting", !self.library.video, self.theme)
                                .on_click(cx.listener(|view, _, _, cx| {
                                    view.set_video_preference(!view.library.video, cx)
                                })),
                        )),
                    )
                    .child(
                        settings_row().child(labeled_toggle(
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
                        )),
                    );
            }
            SettingsSection::Playback => {
                content = content
                    .child(self.setting_row("Audio output", SettingMenu::AudioDevice, cx))
                    .child(self.setting_row("Audio quality", SettingMenu::AudioQuality, cx))
                    .child(self.setting_row("Equalizer", SettingMenu::Equalizer, cx))
                    .child(self.setting_row("Video quality", SettingMenu::VideoQuality, cx))
                    .child(self.setting_row("Playback speed", SettingMenu::Speed, cx))
                    .child(self.setting_row("Podcast speed", SettingMenu::PodcastSpeed, cx))
                    .child(self.setting_row("Sleep timer", SettingMenu::SleepTimer, cx));
            }
            SettingsSection::Privacy => {
                content = content
                    .when(self.account.is_none(), |content| {
                        content.child(
                            about_row(
                                "Clear watch history",
                                "Songs played while signed out on this device",
                            )
                            .id("clear-history")
                            .role(Role::Button)
                            .aria_label("Clear watch history")
                            .keyboard_control_on(self.theme, rgb(DIALOG_SURFACE))
                            .cursor_pointer()
                            .on_click(cx.listener(
                                |view, _, window, cx| {
                                    if let Some(overlay) = &mut view.overlay {
                                        overlay.kind = Overlay::ClearHistory(window.focused(cx));
                                    }
                                    window.focus(&view.settings_selection_focus, cx);
                                    cx.notify();
                                },
                            )),
                        )
                    })
                    .child(
                        settings_row().child(labeled_toggle(
                            "Pause watch history",
                            toggle_switch("pause-history", self.library.pause_history, self.theme)
                                .on_click(cx.listener(|view, _, _, cx| {
                                    view.library.pause_history = !view.library.pause_history;
                                    view.save_preferences();
                                    cx.notify();
                                })),
                        )),
                    );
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
                    UpdateStatus::ManualRequired { release, retry, .. } => {
                        let summary = format!("Version {} couldn't be installed.", release.version);
                        if *retry {
                            (
                                summary,
                                "Try again",
                                AboutUpdateAction::Install(release.clone()),
                            )
                        } else {
                            (
                                summary,
                                "Open release",
                                AboutUpdateAction::OpenUrl(release.url.clone()),
                            )
                        }
                    }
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
                    .role(Role::Button)
                    .aria_label(action_label)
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
                                    .child(summary(update_summary).children(failure_reason)),
                            )
                            .child(action),
                    )
                    .child(
                        settings_row().child(labeled_toggle(
                            "Check for updates automatically",
                            toggle_switch(
                                "auto-check-updates-setting",
                                self.library.check_updates,
                                self.theme,
                            )
                            .track_focus(&self.about_controls[1])
                            .on_click(cx.listener(|view, _, _, cx| {
                                view.set_check_updates(!view.library.check_updates, cx)
                            })),
                        )),
                    )
                    .when(self_update, |content| {
                        content.child(
                            settings_row().child(labeled_toggle(
                                "Install updates automatically",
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
                            )),
                        )
                    })
                    .child(self.link_row(
                        about_row("Project website", "github.com/AksharP5/yt-music-gpui"),
                        "Project website",
                        "https://github.com/AksharP5/yt-music-gpui",
                        3,
                    ))
                    .child(self.link_row(
                        settings_row().child(title_text("YouTube Terms of Service")),
                        "YouTube Terms of Service",
                        "https://www.youtube.com/t/terms",
                        4,
                    ))
                    .child(self.link_row(
                        settings_row().child(title_text("Google Privacy Policy")),
                        "Google Privacy Policy",
                        "https://policies.google.com/privacy",
                        5,
                    ));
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
        let mut overlay = div().absolute().inset_0().child(self.backdrop(
            "Settings",
            body.into_any_element(),
            cx,
        ));
        if let Some(Overlay::ClearHistory(_)) = self.overlay_kind() {
            overlay = overlay.child(
                self.dismiss_layer(Self::close_settings_menu, cx)
                    .on_children_prepainted(self.covers_video())
                    .occlude()
                    .bg(gpui::black().opacity(0.4))
                    .flex()
                    .items_center()
                    .justify_center()
                    .child(self.clear_history_dialog(window, cx)),
            );
        }
        if let Some(Overlay::SettingChoices(kind, _, field)) = self.overlay_kind() {
            let kind = *kind;
            let field = field.get();
            let (choices, selected) = self.setting_choices(kind);
            let margin = px(24.);
            let available = window.viewport_size().height - margin * 2.;
            let height = match kind {
                SettingMenu::Location => LOCATIONS_HEIGHT.min(available),
                _ => available,
            };
            let reveal = selected.filter(|&index| {
                index > 0
                    && self.menu_scroll.bounds_for_item(index).is_none()
                    && self.menu_scroll.max_offset().y == px(0.)
            });
            let focused = self
                .overlay
                .as_ref()
                .and_then(|overlay| overlay.focused_scroll_item);
            let menu = Self::settings_list(&self.menu_scroll, focused)
                .when_some(reveal, |menu, index| {
                    if index + 1 == choices.len() {
                        self.menu_scroll.scroll_to_bottom();
                        return menu;
                    }
                    let scroll = self.menu_scroll.clone();
                    // Country names can wrap. Measure the rows before showing the menu
                    // so it opens on the saved country without a visible jump.
                    let center = kind == SettingMenu::Location;
                    menu.when(center, |menu| menu.invisible())
                        .on_children_prepainted(move |_, window, _| {
                            let Some(row) = scroll.bounds_for_item(index) else {
                                return;
                            };
                            let bounds = scroll.bounds();
                            if center {
                                scroll
                                    .set_offset(point(px(0.), bounds.center().y - row.center().y));
                            } else if row.bottom() > bounds.bottom() {
                                scroll.scroll_to_item(index);
                            } else {
                                return;
                            }
                            window.request_animation_frame();
                        })
                })
                .id("settings-options")
                .role(Role::ListBox)
                .track_focus(&self.settings_focus)
                .tab_group()
                .tab_stop(false)
                .w(field.size.width)
                .max_h(height)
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
                .children(choices.into_iter().enumerate().map(|(index, choice)| {
                    let label = self.setting_label(&choice);
                    div()
                        .id(("setting-option", index))
                        .role(Role::ListBoxOption)
                        .aria_label(label.clone())
                        .aria_selected(selected == Some(index))
                        .tab_index(0)
                        // The web fills the focused option, the current one when the list
                        // opens by mouse or key, and leaves a hovered one clear.
                        .focus(|row| row.bg(rgb(0x636363)))
                        .px(px(16.))
                        // An output's long name takes the lines it needs.
                        .min_h(CHOICE_HEIGHT)
                        .py(px(8.))
                        .flex()
                        .items_center()
                        .text_size(px(16.))
                        .cursor_pointer()
                        .when(selected == Some(index), |row| {
                            row.track_focus(&self.settings_selection_focus)
                                .font_weight(FontWeight::BOLD)
                        })
                        .child(div().flex_1().min_w_0().child(label))
                        .on_click(cx.listener(move |view, _, window, cx| {
                            view.close_settings_menu(window, cx);
                            view.choose_setting(choice.clone(), cx);
                        }))
                }));
            overlay = overlay.child(self.anchored_menu(
                point(field.left(), field.top() - px(11.)),
                margin,
                menu,
                Self::close_settings_menu,
                cx,
            ));
        }
        overlay.into_any_element()
    }
}

struct UpdateCheckContext {
    manual: bool,
    supports_self_update: bool,
    installer_required_update: Option<updates::Version>,
    failed_update: Option<updates::Version>,
    auto_install_enabled: bool,
}

struct UpdateCheckTransition {
    auto_install: Option<updates::ReleaseInfo>,
    retry_after: Option<std::time::Duration>,
}

fn apply_update_check_outcome(
    update_status: &mut UpdateStatus,
    update_failures: &mut u32,
    outcome: updates::CheckOutcome,
    blocker: Option<String>,
    ctx: UpdateCheckContext,
) -> UpdateCheckTransition {
    // Once an install is running or staged for restart, an in-flight check must not
    // disturb it or kick off a competing install.
    let protected = matches!(
        update_status,
        UpdateStatus::Installing(_) | UpdateStatus::ReadyToRestart(_)
    );
    let mut auto_install = None;
    let retry_after = match outcome {
        updates::CheckOutcome::UpToDate => {
            *update_failures = 0;
            if !protected {
                *update_status = UpdateStatus::UpToDate {
                    checked: updates::Version::current(),
                };
            }
            None
        }
        updates::CheckOutcome::Available(release) => {
            if !protected {
                let installer_required = ctx.supports_self_update
                    && ctx.installer_required_update == Some(release.version);
                if installer_required {
                    let reason = match &*update_status {
                        UpdateStatus::ManualRequired {
                            release: failed,
                            reason,
                            ..
                        } if failed.version == release.version => reason.clone(),
                        _ => INSTALLER_REQUIRED_REASON.into(),
                    };
                    *update_status = UpdateStatus::ManualRequired {
                        release,
                        reason,
                        retry: false,
                    };
                } else if let Some(reason) = blocker {
                    *update_status = UpdateStatus::ManualRequired {
                        release,
                        reason,
                        retry: false,
                    };
                } else {
                    if ctx.auto_install_enabled && ctx.failed_update != Some(release.version) {
                        auto_install = Some(release.clone());
                    }
                    *update_status = UpdateStatus::Available(release);
                }
            }
            if auto_install.is_none() {
                *update_failures = 0;
            }
            None
        }
        updates::CheckOutcome::Failed(error) => {
            *update_failures = update_failures.saturating_add(1);
            if ctx.manual && !protected {
                *update_status = UpdateStatus::Failed(error.message);
            }
            error.retry_after
        }
    };
    UpdateCheckTransition {
        auto_install,
        retry_after,
    }
}

#[cfg(test)]
mod tests {
    use super::{UpdateCheckContext, apply_update_check_outcome};
    use crate::updates::{CheckError, CheckOutcome, ReleaseInfo, UpdateStatus, Version};
    use std::time::Duration;

    fn release(patch: u64) -> ReleaseInfo {
        ReleaseInfo {
            version: Version {
                major: 9,
                minor: 0,
                patch,
            },
            url: format!("https://github.com/AksharP5/yt-music-gpui/releases/tag/v9.0.{patch}"),
        }
    }

    #[test]
    fn in_flight_check_does_not_clobber_installing_state() {
        let installing = release(1);
        let newer = release(2);
        let mut status = UpdateStatus::Installing(installing.clone());
        let mut failures = 2;

        // A newer release with auto-install enabled must not overwrite Installing or start a second install.
        let transition = apply_update_check_outcome(
            &mut status,
            &mut failures,
            CheckOutcome::Available(newer.clone()),
            None,
            UpdateCheckContext {
                manual: false,
                supports_self_update: true,
                installer_required_update: None,
                failed_update: None,
                auto_install_enabled: true,
            },
        );
        assert_eq!(status, UpdateStatus::Installing(installing.clone()));
        assert_eq!(transition.auto_install, None);
        assert_eq!(failures, 0);

        // Blocker / installer-required outcomes also leave Installing undisturbed.
        let transition = apply_update_check_outcome(
            &mut status,
            &mut failures,
            CheckOutcome::Available(newer.clone()),
            Some("App is read-only".into()),
            UpdateCheckContext {
                manual: true,
                supports_self_update: true,
                installer_required_update: Some(newer.version),
                failed_update: None,
                auto_install_enabled: true,
            },
        );
        assert_eq!(status, UpdateStatus::Installing(installing.clone()));
        assert_eq!(transition.auto_install, None);

        // Failed check still increments backoff count and preserves retry_after without clobbering status.
        let transition = apply_update_check_outcome(
            &mut status,
            &mut failures,
            CheckOutcome::Failed(CheckError {
                message: "Timed out".into(),
                retry_after: Some(Duration::from_secs(60)),
            }),
            None,
            UpdateCheckContext {
                manual: true,
                supports_self_update: true,
                installer_required_update: None,
                failed_update: None,
                auto_install_enabled: true,
            },
        );
        assert_eq!(status, UpdateStatus::Installing(installing));
        assert_eq!(transition.auto_install, None);
        assert_eq!(transition.retry_after, Some(Duration::from_secs(60)));
        assert_eq!(failures, 1);
    }

    #[test]
    fn finding_an_update_does_not_reset_backoff_before_it_installs() {
        let found = release(1);
        let mut failures = 1;
        let transition = apply_update_check_outcome(
            &mut UpdateStatus::Idle,
            &mut failures,
            CheckOutcome::Available(found.clone()),
            None,
            UpdateCheckContext {
                manual: false,
                supports_self_update: true,
                installer_required_update: None,
                failed_update: None,
                auto_install_enabled: true,
            },
        );
        assert_eq!(transition.auto_install, Some(found));
        assert_eq!(failures, 1);
    }

    #[test]
    fn a_release_that_did_not_install_is_not_installed_again_by_itself() {
        let failed = release(1);
        let check = |found: ReleaseInfo| {
            apply_update_check_outcome(
                &mut UpdateStatus::Idle,
                &mut 0,
                CheckOutcome::Available(found),
                None,
                UpdateCheckContext {
                    manual: false,
                    supports_self_update: true,
                    installer_required_update: None,
                    failed_update: Some(failed.version),
                    auto_install_enabled: true,
                },
            )
            .auto_install
        };
        assert_eq!(check(failed.clone()), None);
        assert_eq!(check(release(2)), Some(release(2)));
    }

    #[test]
    fn in_flight_check_does_not_clobber_ready_to_restart_state() {
        let staged = release(1);
        let newer = release(2);
        let mut status = UpdateStatus::ReadyToRestart(staged.clone());
        let mut failures = 1;

        // Newer available release must not replace ReadyToRestart with Available or auto-install.
        let transition = apply_update_check_outcome(
            &mut status,
            &mut failures,
            CheckOutcome::Available(newer.clone()),
            None,
            UpdateCheckContext {
                manual: false,
                supports_self_update: true,
                installer_required_update: None,
                failed_update: None,
                auto_install_enabled: true,
            },
        );
        assert_eq!(status, UpdateStatus::ReadyToRestart(staged.clone()));
        assert_eq!(transition.auto_install, None);
        assert_eq!(failures, 0);

        // Blocker must not replace ReadyToRestart with ManualRequired.
        let transition = apply_update_check_outcome(
            &mut status,
            &mut failures,
            CheckOutcome::Available(newer.clone()),
            Some("Cannot replace app".into()),
            UpdateCheckContext {
                manual: false,
                supports_self_update: true,
                installer_required_update: None,
                failed_update: None,
                auto_install_enabled: false,
            },
        );
        assert_eq!(status, UpdateStatus::ReadyToRestart(staged.clone()));
        assert_eq!(transition.auto_install, None);

        // Installer-required release must not replace ReadyToRestart with ManualRequired.
        let transition = apply_update_check_outcome(
            &mut status,
            &mut failures,
            CheckOutcome::Available(newer.clone()),
            None,
            UpdateCheckContext {
                manual: true,
                supports_self_update: true,
                installer_required_update: Some(newer.version),
                failed_update: None,
                auto_install_enabled: false,
            },
        );
        assert_eq!(status, UpdateStatus::ReadyToRestart(staged.clone()));
        assert_eq!(transition.auto_install, None);

        // Manual check failure must not replace ReadyToRestart with Failed.
        let transition = apply_update_check_outcome(
            &mut status,
            &mut failures,
            CheckOutcome::Failed(CheckError {
                message: "Offline".into(),
                retry_after: Some(Duration::from_secs(30)),
            }),
            None,
            UpdateCheckContext {
                manual: true,
                supports_self_update: true,
                installer_required_update: None,
                failed_update: None,
                auto_install_enabled: false,
            },
        );
        assert_eq!(status, UpdateStatus::ReadyToRestart(staged));
        assert_eq!(transition.retry_after, Some(Duration::from_secs(30)));
        assert_eq!(failures, 1);
    }
}
