//! Terminal-relative sRGB mixing; Oklab lightness correction and distance.
//! Contrast always uses linear-sRGB relative luminance.
use super::palette::Rgb;

fn linear(value: u8) -> f64 {
    let value = f64::from(value) / 255.0;
    if value <= 0.04045 {
        value / 12.92
    } else {
        ((value + 0.055) / 1.055).powf(2.4)
    }
}

fn encoded(value: f64) -> u8 {
    let value = if value <= 0.0031308 {
        value * 12.92
    } else {
        1.055 * value.powf(1.0 / 2.4) - 0.055
    };
    (value * 255.0).round().clamp(0.0, 255.0) as u8
}

pub fn luminance(rgb: Rgb) -> f64 {
    let [r, g, b] = rgb.map(linear);
    0.2126 * r + 0.7152 * g + 0.0722 * b
}

pub fn contrast(left: Rgb, right: Rgb) -> f64 {
    let left = luminance(left);
    let right = luminance(right);
    (left.max(right) + 0.05) / (left.min(right) + 0.05)
}

fn lab(rgb: Rgb) -> [f64; 3] {
    let [r, g, b] = rgb.map(linear);
    let l = (0.4122214708 * r + 0.5363325363 * g + 0.0514459929 * b).cbrt();
    let m = (0.2119034982 * r + 0.6806995451 * g + 0.1073969566 * b).cbrt();
    let s = (0.0883024619 * r + 0.2817188376 * g + 0.6299787005 * b).cbrt();
    [
        0.2104542553 * l + 0.7936177850 * m - 0.0040720468 * s,
        1.9779984951 * l - 2.4285922050 * m + 0.4505937099 * s,
        0.0259040371 * l + 0.7827717662 * m - 0.8086757660 * s,
    ]
}

fn rgb([l, a, b]: [f64; 3]) -> Rgb {
    let x = (l + 0.3963377774 * a + 0.2158037573 * b).powi(3);
    let y = (l - 0.1055613458 * a - 0.0638541728 * b).powi(3);
    let z = (l - 0.0894841775 * a - 1.2914855480 * b).powi(3);
    [
        4.0767416621 * x - 3.3077115913 * y + 0.2309699292 * z,
        -1.2684380046 * x + 2.6097574011 * y - 0.3413193965 * z,
        -0.0041960863 * x - 0.7034186147 * y + 1.7076147010 * z,
    ]
    .map(encoded)
}

pub fn distance(left: Rgb, right: Rgb) -> f64 {
    let left = lab(left);
    let right = lab(right);
    (0..3).map(|i| (left[i] - right[i]).powi(2)).sum()
}

pub fn mix(from: Rgb, toward: Rgb, amount: f64) -> Rgb {
    if amount == 0.0 {
        return from;
    }
    if amount == 1.0 {
        return toward;
    }
    std::array::from_fn(|i| {
        (f64::from(from[i]) * (1.0 - amount) + f64::from(toward[i]) * amount).round() as u8
    })
}

/// Find the smallest lightness change that meets the target, keeping Oklab's
/// chromatic axes until sRGB gamut clipping is necessary. Test rounded output,
/// not floating-point intermediates, so the emitted color meets the target too.
pub fn readable(color: Rgb, background: Rgb, minimum: f64) -> Rgb {
    if contrast(color, background) >= minimum {
        return color;
    }
    let original = lab(color);
    let mut best = None;
    for end in [0.0, 1.0] {
        let candidate = |l| rgb([l, original[1], original[2]]);
        if contrast(candidate(end), background) < minimum {
            continue;
        }
        let mut good = end;
        let mut bad = original[0];
        for _ in 0..16 {
            let mid = (good + bad) / 2.0;
            if contrast(candidate(mid), background) >= minimum {
                good = mid;
            } else {
                bad = mid;
            }
        }
        let delta = (good - original[0]).abs();
        if best.is_none_or(|(_, distance)| delta < distance) {
            best = Some((candidate(good), delta));
        }
    }
    best.map_or_else(
        || {
            // Some requested ratios are impossible for a given background.
            if contrast([0; 3], background) > contrast([255; 3], background) {
                [0; 3]
            } else {
                [255; 3]
            }
        },
        |(color, _)| color,
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn srgb_contrast_and_roundtrips() {
        assert_eq!(contrast([0; 3], [255; 3]), 21.0);
        assert!((luminance([128; 3]) - 0.21586).abs() < 0.00001);
        for color in [[0; 3], [255; 3], [14, 80, 220], [210, 80, 31]] {
            assert_eq!(rgb(lab(color)), color);
            assert_eq!(mix(color, [0; 3], 0.0), color);
            assert_eq!(mix([0; 3], color, 1.0), color);
        }
    }

    #[test]
    fn relative_mixing_works_in_both_directions() {
        let dark_panel = mix([0; 3], [255; 3], 0.1);
        let light_panel = mix([255; 3], [0; 3], 0.1);
        assert!((20..=30).contains(&dark_panel[0]));
        assert!((225..=235).contains(&light_panel[0]));
        assert_eq!(dark_panel[0], dark_panel[2]);
        assert_eq!(light_panel[0], light_panel[2]);
    }

    #[test]
    fn correction_keeps_readable_colors_and_fixes_both_polarities() {
        for background in [[0; 3], [255; 3], [29, 29, 32], [250, 240, 220], [128; 3]] {
            for color in [[255, 255, 0], [0, 0, 128], [255, 0, 0], [128; 3]] {
                let corrected = readable(color, background, 4.5);
                assert!(
                    contrast(corrected, background) >= 4.5,
                    "{color:?} on {background:?}: {corrected:?}"
                );
                if contrast(color, background) >= 4.5 {
                    assert_eq!(corrected, color);
                }
            }
        }
    }
}
