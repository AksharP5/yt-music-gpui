//! Account menu and sign-in dialog rendering.

use super::{super::*, overlay_surface};

const MENU_SURFACE: u32 = 0x282828;

impl Music {
    pub(in crate::app) fn account_action(
        &self,
        id: &'static str,
        glyph: &'static str,
        label: &'static str,
        cx: &Context<Self>,
        action: impl Fn(&mut Self, &mut Window, &mut Context<Self>) + 'static,
    ) -> impl IntoElement {
        div()
            .id(id)
            .role(Role::MenuItem)
            .aria_label(label)
            .keyboard_control_on(self.theme, rgb(MENU_SURFACE))
            .h(px(40.))
            .px(px(16.))
            .flex()
            .items_center()
            .gap(px(16.))
            .text_size(px(14.))
            .cursor_pointer()
            .hover(|row| row.bg(gpui::white().opacity(0.1)))
            .child(icon(glyph, 18., self.theme.text))
            .child(label)
            .on_click(
                cx.listener(move |view, _, window, cx| view.choose_menu_item(&action, window, cx)),
            )
    }

    pub(in crate::app) fn account_popup(
        &mut self,
        window: &Window,
        cx: &Context<Self>,
    ) -> AnyElement {
        let account = self
            .account
            .as_ref()
            .map(|connection| connection.account.clone());
        let separator = gpui::white().opacity(0.2);
        let mut body = overlay_surface()
            .w(px(300.))
            .rounded(px(12.))
            .overflow_hidden()
            .bg(rgb(MENU_SURFACE))
            .text_color(rgb(0xf1f1f1));
        let signed_in = account.is_some();
        if let Some(account) = account {
            let avatar = self.account_avatar(40.);
            body = body
                .child(
                    div()
                        .p(px(16.))
                        .border_b_1()
                        .border_color(separator)
                        .flex()
                        .items_start()
                        .gap(px(16.))
                        .child(avatar)
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .text_size(px(16.))
                                .line_height(px(22.))
                                .child(
                                    div()
                                        .font_weight(FontWeight::MEDIUM)
                                        .truncate()
                                        .child(account.name),
                                )
                                .child(div().truncate().child(account.handle))
                                .child(
                                    div()
                                        .id("manage-google-account")
                                        .role(Role::Link)
                                        .aria_label("Manage your Google Account")
                                        .keyboard_control_on(self.theme, rgb(MENU_SURFACE))
                                        .mt(px(8.))
                                        .text_size(px(14.))
                                        .text_color(rgb(0x3ea6ff))
                                        .cursor_pointer()
                                        .child("Manage your Google Account")
                                        .on_click(cx.listener(|view, _, window, cx| {
                                            view.close_overlay(window, cx);
                                            cx.open_url("https://myaccount.google.com");
                                        })),
                                ),
                        ),
                )
                .child(
                    div()
                        .py(px(8.))
                        .border_b_1()
                        .border_color(separator)
                        .child(self.account_action(
                            "switch-account",
                            "switch-account",
                            "Switch account",
                            cx,
                            |view, window, cx| view.connect_account(window, cx),
                        ))
                        .child(self.account_action(
                            "sign-out",
                            "logout",
                            "Sign out",
                            cx,
                            |view, _, cx| view.disconnect_account(cx),
                        )),
                );
        }
        let settings = self.account_action(
            "account-settings",
            "settings",
            "Settings",
            cx,
            |view, window, cx| view.open_overlay(Overlay::Settings, window, cx),
        );
        let help = self.account_action("account-help", "help", "Help", cx, |_, _, cx| {
            cx.open_url("https://support.google.com/youtubemusic")
        });
        body = if signed_in {
            body.child(
                div()
                    .py(px(8.))
                    .border_b_1()
                    .border_color(separator)
                    .child(settings),
            )
            .child(div().py(px(8.)).child(help))
        } else {
            // A guest gets the web's single list. Its links open in the browser;
            // "Send feedback" reaches this app's issue tracker rather than Google's
            // in-page form.
            body.child(
                div()
                    .py(px(8.))
                    .child(self.account_action(
                        "account-premium",
                        "premium",
                        "Get Music Premium",
                        cx,
                        |_, _, cx| cx.open_url("https://music.youtube.com/music_premium"),
                    ))
                    .child(settings)
                    .child(self.account_action(
                        "account-terms",
                        "policy",
                        "Terms & privacy policy",
                        cx,
                        |_, _, cx| cx.open_url("https://www.youtube.com/t/terms"),
                    ))
                    .child(help)
                    .child(self.account_action(
                        "account-feedback",
                        "feedback",
                        "Send feedback",
                        cx,
                        |_, _, cx| cx.open_url("https://github.com/AksharP5/yt-music-gpui/issues"),
                    )),
            )
        };
        let width = window.viewport_size().width;
        let right = width - self.account_inset(width.into());
        let position = if signed_in {
            point(right, px(56.))
        } else {
            point(right - px(91.), px(52.))
        };
        self.anchored_menu_from(
            position,
            Anchor::TopRight,
            px(8.),
            body,
            Self::close_overlay,
            cx,
        )
        .id("account-focus")
        .role(Role::Menu)
        .aria_label("Account")
        .into_any_element()
    }

    pub(in crate::app) fn sign_in_dialog(
        &self,
        error: Option<&str>,
        cx: &Context<Self>,
    ) -> AnyElement {
        let (title, description, action): (_, Option<SharedString>, Option<SharedString>) =
            match &self.account_operation {
                Some(AccountOperation::Connecting(_, BrowserConnection::Opening { .. })) => (
                    "Sign in to YouTube Music",
                    Some("Opening your browser…".into()),
                    None,
                ),
                Some(AccountOperation::Connecting(_, BrowserConnection::Offered(offer))) => (
                    "Sign in to YouTube Music",
                    Some(offer.reason.clone().into()),
                    Some(format!("Use {}", offer.browser).into()),
                ),
                Some(AccountOperation::Connecting(_, BrowserConnection::Ready(_))) => (
                    "Sign in to YouTube Music",
                    Some("Finish signing in in your browser, then return to Music.".into()),
                    Some(if error.is_some() {
                        "Try again".into()
                    } else {
                        "Check sign-in".into()
                    }),
                ),
                Some(AccountOperation::Connecting(_, BrowserConnection::Reading(_))) => {
                    ("Signing in…", Some("Checking your account.".into()), None)
                }
                _ => (
                    "Sign in to YouTube Music",
                    None,
                    error.map(|_| "Try again".into()),
                ),
            };
        let body = overlay_surface()
            .w(px(480.))
            .max_w(relative(0.9))
            .p(px(24.))
            .rounded(px(3.))
            .bg(self.theme.panel)
            .border_1()
            .border_color(gpui::white().opacity(0.2))
            .child(
                div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap(px(16.))
                    .child(div().text_size(px(20.)).child(title))
                    .child(self.overlay_close_button("close-sign-in", cx)),
            )
            .when_some(description, |body, description| {
                body.child(
                    div()
                        .mt(px(20.))
                        .text_size(px(14.))
                        .line_height(px(20.))
                        .text_color(self.theme.muted)
                        .child(description),
                )
            })
            .when_some(error, |body, error| {
                body.child(
                    div()
                        .mt(px(16.))
                        .text_size(px(14.))
                        .text_color(rgb(0xf1a6ae))
                        .child(error.to_owned()),
                )
            })
            .when_some(action, |body, action| {
                body.child(
                    div().mt(px(24.)).flex().justify_end().child(
                        div()
                            .id("check-sign-in")
                            .role(Role::Button)
                            .aria_label(action.clone())
                            .keyboard_control(self.theme)
                            .px(px(16.))
                            .h(px(36.))
                            .flex()
                            .items_center()
                            .rounded_full()
                            .bg(self.theme.text)
                            .text_color(self.theme.bg)
                            .cursor_pointer()
                            .child(action)
                            .on_click(
                                cx.listener(|view, _, window, cx| view.connect_account(window, cx)),
                            ),
                    ),
                )
            });
        self.backdrop(title, body.into_any_element(), cx)
    }

    /// Open music.youtube.com's anchored sign-in popover near the clicked control.
    pub(in crate::app) fn open_sign_in_prompt(
        &mut self,
        prompt: SignInPrompt,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let anchor = window.mouse_position();
        self.open_overlay(Overlay::SignInPrompt(prompt), window, cx);
        if let Some(overlay) = &mut self.overlay {
            overlay.placement = Some(OverlayPlacement::Pointer(anchor));
        }
    }

    /// music.youtube.com's anchored blue sign-in popover before launching browser sign-in.
    pub(in crate::app) fn sign_in_prompt_popover(
        &self,
        prompt: SignInPrompt,
        window: &Window,
        cx: &Context<Self>,
    ) -> AnyElement {
        const WIDTH: f32 = 320.;
        let (title, description) = prompt.copy();
        let ink = rgb(0x0f0f0f);
        let viewport = window.viewport_size();
        let (title_size, title_line) = if viewport.width < px(616.) {
            (24., 32.)
        } else {
            (28., 38.)
        };
        let body = overlay_surface()
            .id("overlay-body")
            .w(px(WIDTH))
            .p(px(16.))
            .rounded(px(2.))
            .bg(rgb(0x3ea6ff))
            .text_color(ink)
            .flex()
            .flex_col()
            .child(
                div()
                    .text_size(px(title_size))
                    .line_height(px(title_line))
                    .font_weight(FontWeight::BOLD)
                    .child(title),
            )
            .child(
                div()
                    .mt(px(4.))
                    .text_size(px(14.))
                    .line_height(px(20.))
                    .child(description),
            )
            .child(
                div().mt(px(16.)).flex().justify_end().child(
                    div()
                        .id("prompt-sign-in")
                        .role(Role::Button)
                        .aria_label("Sign in")
                        .keyboard_control(self.theme)
                        .h(px(36.))
                        .px(px(16.))
                        .rounded_full()
                        .bg(rgb(0xf1f1f1))
                        .hover(|button| button.bg(rgb(0xd9d9d9)))
                        .text_color(ink)
                        .text_size(px(14.))
                        .font_weight(FontWeight::MEDIUM)
                        .flex()
                        .items_center()
                        .justify_center()
                        .cursor_pointer()
                        .child("Sign in")
                        .on_click(
                            cx.listener(|view, _, window, cx| view.connect_account(window, cx)),
                        ),
                ),
            );
        // The web hangs the prompt from the menu button that opened it: below the button,
        // or above when there's no room, lined up with its left edge, or with its right edge
        // when that would run past the window.
        if let Some(button) = self.overlay.as_ref().and_then(OpenOverlay::button_bounds) {
            let left = if button.left() + px(WIDTH) <= viewport.width {
                button.left()
            } else {
                (button.right() - px(WIDTH)).max(px(8.))
            };
            // The spacer covers the button, so the anchor's flip to fit lands the prompt
            // just above it.
            return self
                .dismiss_layer(Self::close_overlay, cx)
                .occlude()
                .child(
                    anchored().position(point(left, button.top())).child(
                        div()
                            .flex()
                            .flex_col()
                            .child(div().h(button.size.height))
                            .child(
                                div()
                                    .on_children_prepainted(self.covers_video())
                                    .child(body),
                            ),
                    ),
                )
                .id("dialog-focus")
                .role(Role::Dialog)
                .aria_label(title)
                .into_any_element();
        }
        let ratings = self.rating_bounds.get();
        let (position, anchor) = match self.overlay.as_ref().and_then(OpenOverlay::pointer) {
            Some(pointer) => (pointer, Anchor::TopLeft),
            // Only the player bar's Dislike opens without a pointer anchor. The web shows
            // its prompt just above the bar's Like and Dislike.
            None if !ratings.is_empty() => (ratings.origin, Anchor::BottomLeft),
            None => {
                let centered = point((viewport.width - px(WIDTH)) / 2., viewport.height / 3.);
                (centered, Anchor::TopLeft)
            }
        };
        self.anchored_menu_from(position, anchor, px(8.), body, Self::close_overlay, cx)
            .id("dialog-focus")
            .role(Role::Dialog)
            .aria_label(title)
            .into_any_element()
    }
}
