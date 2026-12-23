//! The red number on the tray icon: tasks with news that was not looked at yet, so that a
//! missed popup is not lost. Linux draws its own, see `tray`.

/// Pixels on each side.
pub const SIZE: usize = 28;
/// White digits 1 to 9 and "9+", one after the other.
const DIGITS: &[u8; SIZE * SIZE * 10] = include_bytes!("digits.a8");

/// Red disc with the number, as red, green, blue and alpha. None when there is nothing new.
pub fn pixels(count: usize) -> Option<Vec<[u8; 4]>> {
    let digit = count.checked_sub(1)?.min(9) * SIZE * SIZE;
    let middle = (SIZE as f32 - 1.0) / 2.0;
    let dot = |i: usize| {
        let (x, y) = ((i % SIZE) as f32 - middle, (i / SIZE) as f32 - middle);
        let alpha = (SIZE as f32 / 2.0 - x.hypot(y)).clamp(0.0, 1.0) * 255.0;
        let white = |c: u32| (c + (255 - c) * u32::from(DIGITS[digit + i]) / 255) as u8;
        [white(0xd1), white(0x2c), white(0x24), alpha as u8]
    };
    Some((0..SIZE * SIZE).map(dot).collect())
}

/// Put the badge in the lower right corner of a square picture.
#[cfg(any(windows, test))]
pub fn stamp(picture: &mut [[u8; 4]], side: usize, count: usize) {
    let Some(badge) = pixels(count) else { return };
    let from = side - SIZE;
    for (i, [r, g, b, a]) in badge.into_iter().enumerate() {
        let p = &mut picture[(from + i / SIZE) * side + from + i % SIZE];
        if a > 0 {
            let mix = |new: u8, old: u8| ((u32::from(new) * u32::from(a) + u32::from(old) * (255 - u32::from(a))) / 255) as u8;
            *p = [mix(r, p[0]), mix(g, p[1]), mix(b, p[2]), a.max(p[3])];
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn badge_has_a_number_and_stays_in_its_corner() {
        assert!(pixels(0).is_none());
        assert_ne!(pixels(1), pixels(2));
        assert_eq!(pixels(10), pixels(250));
        assert_eq!(pixels(3).unwrap()[0][3], 0);
        let mut picture = vec![[1, 2, 3, 4]; 44 * 44];
        stamp(&mut picture, 44, 0);
        assert!(picture.iter().all(|p| *p == [1, 2, 3, 4]));
        stamp(&mut picture, 44, 5);
        assert_eq!(picture[0], [1, 2, 3, 4]);
        assert_eq!(picture[30 * 44 + 18][3], 255);
    }
}
