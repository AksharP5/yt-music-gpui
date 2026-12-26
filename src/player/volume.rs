//! music.youtube.com's volume curve, in terms of mpv's.

/// The mpv volume that plays the slider's `percent` as loud as the website does. The web turns
/// its slider into a share of full amplitude, and mpv cubes its own volume to get one.
pub(crate) fn mpv_volume(percent: f64) -> f64 {
    let amplitude = ((0.03917 * percent + 2.82823).exp2() - 7.13431).clamp(0., 100.);
    (amplitude / 100.).cbrt() * 100.
}

/// The share of full amplitude, in percent, that mpv plays at its `volume`.
pub(super) fn amplitude(volume: f64) -> f64 {
    (volume / 100.).powi(3) * 100.
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_slider_is_as_loud_as_on_the_website() {
        for (percent, website) in [
            (0., 0),
            (10., 2),
            (25., 7),
            (50., 20),
            (75., 47),
            (100., 100),
        ] {
            assert_eq!(amplitude(mpv_volume(percent)).round() as u32, website);
        }
    }
}
