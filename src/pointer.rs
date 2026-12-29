// DXGI can return a separate hardware cursor, with a padded pitch. Convert only
// changes of shape, never the entire desktop. The shader handles AND / XOR masks.
pub struct Shape {
    pub pixels: Vec<u8>,
    pub width: u32,
    pub height: u32,
    pub masked: bool,
}
pub const MAX_BYTES: usize = 4 * 1024 * 1024;

pub fn unpack(kind: u32, w: u32, h: u32, pitch: u32, data: &[u8]) -> Option<Shape> {
    const MONO: u32 = 1;
    const COLOR: u32 = 2;
    const MASKED: u32 = 4;
    let mono = kind == MONO;
    if !matches!(kind, MONO | COLOR | MASKED)
        || w == 0
        || w > 1024
        || h == 0
        || h > 2048
        || (mono && h % 2 != 0)
    {
        return None;
    }
    let width = w as usize;
    let height = if mono { h / 2 } else { h } as usize;
    let stride = pitch as usize;
    let row = if mono { width.div_ceil(8) } else { width * 4 };
    let size = width * height * 4;
    if size > MAX_BYTES || stride < row || stride.checked_mul(h as usize)? > data.len() {
        return None;
    }
    let mut pixels = Vec::with_capacity(size);
    for y in 0..height {
        let offset = y * stride;
        if mono {
            for x in 0..width {
                let idx = offset + x / 8;
                let bit = 0x80 >> (x % 8);
                let and = if data[idx] & bit != 0 { 255 } else { 0 };
                let xor = if data[idx + height * stride] & bit != 0 {
                    255
                } else {
                    0
                };
                pixels.extend([xor, xor, xor, and]);
            }
        } else {
            pixels.extend(&data[offset..offset + row]);
        }
    }
    Some(Shape {
        pixels,
        width: w,
        height: height as u32,
        masked: kind != COLOR,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn mono_pixels_have_correct_and_xor_masks() {
        let s = unpack(1, 4, 2, 2, &[0b00110000, 0, 0b01010000, 0]).unwrap();
        assert_eq!((s.width, s.height, s.masked), (4, 1, true));
        assert_eq!(
            s.pixels,
            [0, 0, 0, 0, 255, 255, 255, 0, 0, 0, 0, 255, 255, 255, 255, 255]
        );
    }
    #[test]
    fn color_rows_skip_pitch_padding() {
        let data = [1, 2, 3, 4, 255, 255, 5, 6, 7, 8, 0, 0];
        let cursor = unpack(2, 1, 2, 6, &data).unwrap();
        assert!(!cursor.masked);
        assert_eq!(cursor.pixels, [1, 2, 3, 4, 5, 6, 7, 8]);
        assert!(unpack(4, 1, 2, 6, &data).unwrap().masked);
    }
    #[test]
    fn invalid_cursor_is_ignored() {
        assert!(unpack(1, 8, 5, 1, &[0; 8]).is_none());
        assert!(unpack(2, 3, 1, 1, &[0; 12]).is_none());
        assert!(unpack(2, 2, 2, 8, &[0; 4]).is_none());
        assert!(unpack(4, u32::MAX, 2, u32::MAX, &[]).is_none());
    }
}
