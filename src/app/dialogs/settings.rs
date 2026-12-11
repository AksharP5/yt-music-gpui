//! Settings sections, controls, and selection menus.

use super::{super::*, overlay_surface};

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

const SECTIONS: [(SettingsSection, &str); 3] = [
    (SettingsSection::General, "General"),
    (SettingsSection::Playback, "Playback"),
    (SettingsSection::About, "About"),
];

fn settings_row() -> Div {
    div().py(px(20.)).border_b_1().border_color(rgb(0x4e4e4e))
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
    pub(in crate::app) fn focused_settings_category(
        &self,
        window: &Window,
    ) -> Option<SettingsSection> {
        SECTIONS
            .into_iter()
            .map(|(section, _)| section)
            .find(|section| self.settings_categories[*section as usize].is_focused(window))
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
        let field_bounds = Rc::new(Cell::new(Bounds::default()));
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
                    .keyboard_control_on(self.theme, rgb(DIALOG_SURFACE))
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
                            move |bounds, _, _| measured_bounds.set(bounds),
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
                            field_bounds.get(),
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
                content = content.child(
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
                                .child("Don't play music videos"),
                        )
                        .child(
                            div()
                                .id("audio-only-setting")
                                .keyboard_control_on(self.theme, rgb(DIALOG_SURFACE))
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
                                        .bg(if self.library.video {
                                            gpui::white().opacity(0.3)
                                        } else {
                                            rgba(0x3ea6ff4d).into()
                                        })
                                        .child(
                                            div()
                                                .absolute()
                                                .top(px(-3.))
                                                .left(px(if self.library.video { 0. } else { 16. }))
                                                .size(px(20.))
                                                .rounded_full()
                                                // The web's 5px CSS blur as GPUI's sigma.
                                                .shadow(vec![
                                                    BoxShadow::new(
                                                        px(0.),
                                                        px(1.),
                                                        gpui::black().opacity(0.6),
                                                    )
                                                    .blur_radius(px(2.5)),
                                                ])
                                                .bg(if self.library.video {
                                                    rgb(0x909090)
                                                } else {
                                                    rgb(0x3ea6ff)
                                                }),
                                        ),
                                )
                                .on_click(cx.listener(|view, _, _, cx| {
                                    view.set_video_mode(!view.library.video, cx)
                                })),
                        ),
                );
            }
            SettingsSection::Playback => {
                content = content
                    .child(self.setting_row("Audio quality", SettingMenu::AudioQuality, cx))
                    .child(self.setting_row("Video quality", SettingMenu::VideoQuality, cx))
                    .child(self.setting_row("Playback speed", SettingMenu::Speed, cx));
            }
            SettingsSection::About => {
                content = content
                    .child(about_row(
                        "YouTube Music",
                        format!("Version {}", env!("CARGO_PKG_VERSION")),
                    ))
                    .child(
                        about_row("Project website", "github.com/AksharP5/yt-music-gpui")
                            .id("music-project")
                            .keyboard_control_on(self.theme, rgb(DIALOG_SURFACE))
                            .cursor_pointer()
                            .on_click(|_, _, cx| {
                                cx.open_url("https://github.com/AksharP5/yt-music-gpui")
                            }),
                    );
            }
        }
        let body = overlay_surface()
            // The web's sizes include its 1px border.
            .w(px(if window.viewport_size().width >= px(936.) {
                902.
            } else {
                570.
            }))
            .max_w(window.viewport_size().width - px(46.))
            .h(px(585.))
            .max_h(window.viewport_size().height - px(48.))
            .flex()
            .flex_col()
            .rounded(px(3.))
            .bg(rgb(DIALOG_SURFACE))
            .border_1()
            .border_color(gpui::white().opacity(0.1))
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
                        icon_button(
                            "close-settings",
                            icon("close", 24., gpui::white().opacity(0.5)),
                            None,
                            self.theme,
                        )
                        .hint("Close or remove", self.theme)
                        .size(px(24.))
                        .on_click(
                            cx.listener(|view, _, window, cx| view.close_overlay(window, cx)),
                        ),
                    ),
            )
            .child(
                div()
                    .flex_1()
                    .min_h_0()
                    .flex()
                    .when(!phone || listed, |body| body.child(categories))
                    .when(!listed, |body| body.child(content)),
            );
        let mut overlay = div()
            .absolute()
            .inset_0()
            .child(self.backdrop(body.into_any_element(), cx));
        if let Some(Overlay::SettingChoices(kind, _, field)) = self.overlay {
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
            let menu = div()
                .id("settings-options")
                .track_focus(&self.settings_focus)
                .tab_group()
                .tab_stop(false)
                .w(field.size.width)
                .max_h(px(320.))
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
                        .focus_visible(|row| row.bg(rgb(0x636363)))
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
                        .hover(|row| row.bg(rgb(0x636363)))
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
                px(24.),
                menu,
                Self::close_settings_menu,
                cx,
            ));
        }
        overlay.into_any_element()
    }
}
