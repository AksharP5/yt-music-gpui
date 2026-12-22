use serde::{Deserialize, Serialize};

/// The octave bands of a preset's gains, in Hz.
const BANDS: [f64; 10] = [
    31., 62., 125., 250., 500., 1000., 2000., 4000., 8000., 16000.,
];

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Equalizer {
    #[default]
    Off,
    Acoustic,
    BassBoost,
    BassReducer,
    Electronic,
    HipHop,
    Rock,
    TrebleBoost,
    TrebleReducer,
    Vocal,
}

impl Equalizer {
    pub const ALL: [Self; 10] = [
        Self::Off,
        Self::Acoustic,
        Self::BassBoost,
        Self::BassReducer,
        Self::Electronic,
        Self::HipHop,
        Self::Rock,
        Self::TrebleBoost,
        Self::TrebleReducer,
        Self::Vocal,
    ];

    pub fn label(self) -> &'static str {
        match self {
            Self::Off => "Off",
            Self::Acoustic => "Acoustic",
            Self::BassBoost => "Bass boost",
            Self::BassReducer => "Bass reducer",
            Self::Electronic => "Electronic",
            Self::HipHop => "Hip-hop",
            Self::Rock => "Rock",
            Self::TrebleBoost => "Treble boost",
            Self::TrebleReducer => "Treble reducer",
            Self::Vocal => "Vocal",
        }
    }

    /// Gains in dB, one for each of `BANDS`.
    fn gains(self) -> [f64; 10] {
        match self {
            Self::Off => [0.; 10],
            Self::Acoustic => [3., 3., 2., 1., 1., 1., 2., 2., 2., 1.],
            Self::BassBoost => [5., 4., 3., 2., 0., 0., 0., 0., 0., 0.],
            Self::BassReducer => [-5., -4., -3., -2., 0., 0., 0., 0., 0., 0.],
            Self::Electronic => [4., 3., 1., 0., -2., 1., 0., 1., 3., 4.],
            Self::HipHop => [4., 3., 1., 2., -1., -1., 1., 0., 1., 2.],
            Self::Rock => [4., 3., 2., 0., -1., -1., 0., 2., 3., 3.],
            Self::TrebleBoost => [0., 0., 0., 0., 0., 0., 2., 3., 4., 5.],
            Self::TrebleReducer => [0., 0., 0., 0., 0., 0., -2., -3., -4., -5.],
            Self::Vocal => [-3., -2., -1., 1., 3., 3., 3., 2., 0., -1.],
        }
    }

    /// The loudest this preset makes any frequency, in dB. Neighbouring bands overlap, so
    /// it is more than the largest gain.
    fn peak(self) -> f64 {
        // From 20 Hz to 20 kHz in twelfths of an octave.
        (0..120)
            .map(|step| 20. * 2f64.powf(f64::from(step) / 12.))
            .map(|frequency| {
                BANDS
                    .into_iter()
                    .zip(self.gains())
                    .map(|(band, gain)| {
                        // The response of a peaking filter one octave wide.
                        let amplitude = 10f64.powf(gain / 40.);
                        let ratio = frequency / band;
                        let detune = (1. - ratio * ratio).powi(2);
                        let width = ratio * ratio / 2.;
                        10. * ((detune + width * amplitude * amplitude)
                            / (detune + width / (amplitude * amplitude)))
                            .log10()
                    })
                    .sum()
            })
            .fold(0., f64::max)
    }

    /// mpv's `af` value. It turns the sound down by the preset's peak first, so a boost
    /// doesn't distort a song that is already at full volume. FFmpeg's digital filters peak
    /// up to 0.6 dB above `peak` in the top bands.
    pub(super) fn filter(self) -> String {
        if self == Self::Off {
            return String::new();
        }
        let bands: String = BANDS
            .into_iter()
            .zip(self.gains())
            .filter(|(_, gain)| *gain != 0.)
            .map(|(band, gain)| format!(",equalizer=f={band}:t=o:w=1:g={gain}"))
            .collect();
        format!("lavfi=[volume={:.1}dB{bands}]", -self.peak() - 0.7)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_boost_is_turned_down_by_what_its_overlapping_bands_add_up_to() {
        // Peaks measured from FFmpeg's response to an impulse at 48 kHz.
        for (equalizer, measured) in [
            (Equalizer::Acoustic, 3.96),
            (Equalizer::BassBoost, 5.88),
            (Equalizer::Vocal, 4.19),
            (Equalizer::BassReducer, 0.),
        ] {
            let peak = equalizer.peak();
            assert!((peak - measured).abs() < 0.1, "{equalizer:?}: {peak}");
        }
    }
}
