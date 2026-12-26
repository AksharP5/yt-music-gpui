//! A header's cover, and the large copy a click opens, as on music.youtube.com.

use super::*;

/// The web asks for covers this big, and shows them no larger.
const LARGEST: f32 = 1425.;
const OPEN: Duration = Duration::from_millis(300);
const GROW: Duration = Duration::from_millis(200);
/// How much the pointer enlarges a header's cover.
const GROWTH: f32 = 0.05;

#[derive(Clone)]
pub(in crate::app) struct Cover {
    pub(in crate::app) url: String,
    /// The name of the page the cover belongs to.
    pub(in crate::app) title: String,
    /// The size of the copy in the header, which stands in while the large one loads.
    pub(in crate::app) size: Size<Pixels>,
}

#[derive(Default)]
struct Hover {
    inside: bool,
    from: f32,
    changed: Option<Instant>,
}

impl Hover {
    fn target(&self) -> f32 {
        if self.inside { 1. } else { 0. }
    }

    /// How far grown the cover is, from 0 to 1, and whether it is still moving.
    fn grown(&self) -> (f32, bool) {
        let progress = self.changed.map_or(1., |changed| {
            changed.elapsed().as_secs_f32() / GROW.as_secs_f32()
        });
        if progress >= 1. {
            return (self.target(), false);
        }
        let eased = cubic_bezier(0.42, 0., 0.58, 1., progress);
        (self.from + (self.target() - self.from) * eased, true)
    }
}

#[derive(IntoElement)]
pub(in crate::app) struct HeaderCover {
    pub(in crate::app) image: Arc<RenderImage>,
    pub(in crate::app) cover: Cover,
    pub(in crate::app) music: WeakEntity<Music>,
}

impl RenderOnce for HeaderCover {
    fn render(self, window: &mut Window, cx: &mut App) -> impl IntoElement {
        let hover = window.use_keyed_state("header-cover-hover", cx, |_, _| Hover::default());
        let (grown, moving) = hover.read(cx).grown();
        if moving {
            window.request_animation_frame();
        }
        let size = self.cover.size;
        let grown = GROWTH * grown;
        let (cover, music) = (self.cover, self.music);
        div()
            .id("header-cover")
            .role(Role::Button)
            .aria_label("Enlarge cover")
            .relative()
            .w(size.width)
            .h(size.height)
            .flex_shrink_0()
            .cursor_pointer()
            .child(
                img(self.image)
                    .absolute()
                    .left(size.width * (-grown / 2.))
                    .top(size.height * (-grown / 2.))
                    .w(size.width * (1. + grown))
                    .h(size.height * (1. + grown))
                    .rounded(px(12. * (1. + grown)))
                    .object_fit(ObjectFit::Cover),
            )
            .on_hover(move |&inside, _, cx| {
                let still = cx.reduce_motion();
                hover.update(cx, |hover, cx| {
                    *hover = Hover {
                        inside,
                        from: hover.grown().0,
                        changed: (!still).then(Instant::now),
                    };
                    cx.notify();
                });
            })
            .on_click(move |_, window, cx| {
                let _ = music.update(cx, |music, cx| {
                    music.open_overlay(Overlay::Cover(cover.clone()), window, cx);
                });
            })
    }
}

impl Music {
    pub(super) fn cover_dialog(
        &mut self,
        cover: &Cover,
        window: &Window,
        cx: &Context<Self>,
    ) -> AnyElement {
        let viewport = window.viewport_size();
        let scale = (viewport.width * 0.9 / cover.size.width)
            .min(viewport.height * 0.9 / cover.size.height)
            .min(px(LARGEST) / cover.size.width.max(cover.size.height));
        let full = cover.size.map(|side| side * scale);
        let image = self
            .artwork
            .get(&cover.url, full)
            .or_else(|| self.artwork.get(&cover.url, cover.size));
        let picture = overlay_surface()
            .rounded(px(8.))
            .shadow(vec![
                BoxShadow::new(px(0.), px(4.), gpui::black().opacity(0.5)).blur_radius(px(10.)),
            ])
            .children(image.map(|image| {
                img(image)
                    .size_full()
                    .rounded(px(8.))
                    .object_fit(ObjectFit::Cover)
            }))
            .with_animation("cover-grow", Animation::new(OPEN), move |picture, delta| {
                let shown = 0.5 + 0.5 * cubic_bezier(0.34, 1.56, 0.64, 1., delta);
                picture.w(full.width * shown).h(full.height * shown)
            });
        self.dialog_layer(cover.title.clone(), 0.5, cx)
            .child(picture)
            .child(
                self.dialog_dismiss("close-cover", self.theme.text, cx)
                    .size(px(36.))
                    .absolute()
                    .top(px(20.))
                    .right(px(20.)),
            )
            .with_animation("cover-fade", Animation::new(OPEN), |layer, delta| {
                layer.opacity(cubic_bezier(0., 0., 0.58, 1., delta))
            })
            .into_any_element()
    }
}
