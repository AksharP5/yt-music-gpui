//! Run on the main thread, as required by GPUI's Mac platform.
use anyhow::{Context, Result, ensure};
use gpui::{RenderGlyphParams, font, px};
use std::borrow::Cow;

fn main() -> Result<()> {
    let text = gpui_platform::current_platform(true).text_system();
    text.add_fonts(vec![Cow::Borrowed(include_bytes!(
        "../assets/fonts/Roboto.ttf"
    ))])?;
    let font_id = text.font_id(&font("Roboto"))?;
    for letter in "Home".chars() {
        let params = RenderGlyphParams {
            font_id,
            glyph_id: text
                .glyph_for_char(font_id, letter)
                .context("missing Home glyph")?,
            font_size: px(16.),
            subpixel_variant: Default::default(),
            scale_factor: 2.,
            is_emoji: false,
            subpixel_rendering: false,
            dilation: 0,
        };
        let bounds = text.glyph_raster_bounds(&params)?;
        let (_, mask) = text.rasterize_glyph(&params, bounds)?;
        ensure!(
            mask.iter().any(|&pixel| pixel != 0),
            "Roboto {letter} drew no ink"
        );
    }
    Ok(())
}
