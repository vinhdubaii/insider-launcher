//! Helpers for Minecraft skin pictures.
//!
//! A skin is a 64x64 (or old 64x32) picture where each body part sits at a
//! fixed place. `preview` cuts the front of every part out and puts them
//! together into a small standing figure.

use base64::Engine;
use base64::engine::general_purpose::STANDARD;

/// Size of one skin pixel in the preview.
pub const SCALE: u32 = 8;
/// Preview size in pixels. The figure is 16 skin pixels wide and 32 tall.
pub const PREVIEW_WIDTH: u32 = 16 * SCALE;
pub const PREVIEW_HEIGHT: u32 = 32 * SCALE;

const FIGURE_WIDTH: usize = 16;
const FIGURE_HEIGHT: usize = 32;

/// A picture as raw RGBA bytes, row by row.
struct Texture<'a> {
    rgba: &'a [u8],
    width: usize,
    height: usize,
}

impl Texture<'_> {
    fn pixel(&self, x: usize, y: usize) -> [u8; 4] {
        let at = (y * self.width + x) * 4;
        [
            self.rgba[at],
            self.rgba[at + 1],
            self.rgba[at + 2],
            self.rgba[at + 3],
        ]
    }

    /// Skins have a 64 pixel width and either 32 or 64 pixels of height.
    fn is_valid(&self) -> bool {
        self.width == 64
            && (self.height == 32 || self.height == 64)
            && self.rgba.len() == self.width * self.height * 4
    }

    /// The 64x64 format has its own left arm and leg, the old one does not.
    fn is_modern(&self) -> bool {
        self.height == 64
    }
}

/// Where a part comes from in the skin and where it goes in the figure.
struct Part {
    from: (usize, usize),
    size: (usize, usize),
    to: (usize, usize),
    flip: bool,
}

/// Slim skins have 3 pixel wide arms. Their last arm column is left empty.
pub fn is_slim(rgba: &[u8], width: u32, height: u32) -> bool {
    let texture = Texture {
        rgba,
        width: width as usize,
        height: height as usize,
    };
    if !texture.is_valid() || !texture.is_modern() {
        return false;
    }
    (20..32).all(|y| texture.pixel(55, y)[3] == 0)
}

/// Draws the front of the skin as a standing figure, `SCALE` times bigger.
/// Returns RGBA bytes of `PREVIEW_WIDTH` x `PREVIEW_HEIGHT`, or `None` when
/// the picture is not a skin.
pub fn preview(rgba: &[u8], width: u32, height: u32, slim: bool) -> Option<Vec<u8>> {
    let texture = Texture {
        rgba,
        width: width as usize,
        height: height as usize,
    };
    if !texture.is_valid() {
        return None;
    }

    let arm = if slim { 3 } else { 4 };
    let mut figure = vec![[0u8; 4]; FIGURE_WIDTH * FIGURE_HEIGHT];

    // The base layer first, the overlay layer (hat, jacket, sleeves, pants)
    // on top of it.
    for overlay in [false, true] {
        let top = |base: usize, over: usize| if overlay { over } else { base };

        // Head and body.
        draw(&mut figure, &texture, &Part { from: (top(8, 40), 8), size: (8, 8), to: (4, 0), flip: false });
        draw(&mut figure, &texture, &Part { from: (20, top(20, 36)), size: (8, 12), to: (4, 8), flip: false });

        // The arm on the left of the picture is the skin's right arm.
        draw(&mut figure, &texture, &Part { from: (44, top(20, 36)), size: (arm, 12), to: (4 - arm, 8), flip: false });
        // Right leg.
        draw(&mut figure, &texture, &Part { from: (4, top(20, 36)), size: (4, 12), to: (4, 20), flip: false });

        if texture.is_modern() {
            draw(&mut figure, &texture, &Part { from: (top(36, 52), 52), size: (arm, 12), to: (12, 8), flip: false });
            draw(&mut figure, &texture, &Part { from: (top(20, 4), 52), size: (4, 12), to: (8, 20), flip: false });
        } else if !overlay {
            // Old skins reuse the right limbs, turned around.
            draw(&mut figure, &texture, &Part { from: (44, 20), size: (arm, 12), to: (12, 8), flip: true });
            draw(&mut figure, &texture, &Part { from: (4, 20), size: (4, 12), to: (8, 20), flip: true });
        }
    }

    let mut bytes = vec![0u8; (PREVIEW_WIDTH * PREVIEW_HEIGHT * 4) as usize];
    let scale = SCALE as usize;
    for y in 0..FIGURE_HEIGHT * scale {
        for x in 0..FIGURE_WIDTH * scale {
            let pixel = figure[(y / scale) * FIGURE_WIDTH + x / scale];
            let at = (y * PREVIEW_WIDTH as usize + x) * 4;
            bytes[at..at + 4].copy_from_slice(&pixel);
        }
    }
    Some(bytes)
}

/// Copies a part of the skin onto the figure, blending transparent pixels.
fn draw(figure: &mut [[u8; 4]], texture: &Texture, part: &Part) {
    // Old 64x32 skins have no overlay for the body and limbs.
    if part.from.0 + part.size.0 > texture.width
        || part.from.1 + part.size.1 > texture.height
    {
        return;
    }

    for dy in 0..part.size.1 {
        for dx in 0..part.size.0 {
            let source_x = if part.flip { part.size.0 - 1 - dx } else { dx };
            let source = texture.pixel(part.from.0 + source_x, part.from.1 + dy);

            let at = (part.to.1 + dy) * FIGURE_WIDTH + part.to.0 + dx;
            figure[at] = blend(figure[at], source);
        }
    }
}

/// Puts `top` over `bottom` ("over" blending, straight alpha).
fn blend(bottom: [u8; 4], top: [u8; 4]) -> [u8; 4] {
    let top_alpha = f32::from(top[3]) / 255.0;
    let bottom_alpha = f32::from(bottom[3]) / 255.0;
    let alpha = top_alpha + bottom_alpha * (1.0 - top_alpha);
    if alpha <= 0.0 {
        return [0; 4];
    }

    let mix = |t: u8, b: u8| {
        let value = (f32::from(t) * top_alpha
            + f32::from(b) * bottom_alpha * (1.0 - top_alpha))
            / alpha;
        value.round().clamp(0.0, 255.0) as u8
    };
    [
        mix(top[0], bottom[0]),
        mix(top[1], bottom[1]),
        mix(top[2], bottom[2]),
        (alpha * 255.0).round() as u8,
    ]
}

/// Size of the cape preview: the back of a cape is 10x16 skin pixels.
pub const CAPE_PREVIEW_WIDTH: u32 = 10 * SCALE;
pub const CAPE_PREVIEW_HEIGHT: u32 = 16 * SCALE;

/// Cuts the outside of a cape (the side seen from behind) out of its texture
/// and makes it `SCALE` times bigger. Capes are 64x32, or a multiple of that
/// for high resolution capes. `None` when the picture is not a cape.
pub fn cape_preview(rgba: &[u8], width: u32, height: u32) -> Option<Vec<u8>> {
    let (width, height) = (width as usize, height as usize);
    if width == 0
        || width % 64 != 0
        || height != width / 2
        || rgba.len() != width * height * 4
    {
        return None;
    }

    let unit = width / 64;
    let scale = SCALE as usize;
    let mut bytes =
        vec![0u8; (CAPE_PREVIEW_WIDTH * CAPE_PREVIEW_HEIGHT * 4) as usize];

    for y in 0..16 * scale {
        for x in 0..10 * scale {
            // The cape starts one cape pixel in from the corner. Taking the
            // middle of a cape pixel keeps high resolution capes crisp.
            let source_x = (1 + x / scale) * unit + unit / 2;
            let source_y = (1 + y / scale) * unit + unit / 2;
            let at = (source_y * width + source_x) * 4;
            let to = (y * CAPE_PREVIEW_WIDTH as usize + x) * 4;
            bytes[to..to + 4].copy_from_slice(&rgba[at..at + 4]);
        }
    }
    Some(bytes)
}

/// Reads the bytes of a `data:...;base64,...` address.
pub fn decode_data_url(address: &str) -> Option<Vec<u8>> {
    let rest = address.strip_prefix("data:")?;
    let (header, payload) = rest.split_once(',')?;
    if !header.ends_with(";base64") {
        return None;
    }
    STANDARD.decode(payload.trim()).ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A skin where every pixel has the colour given by `paint`.
    fn skin(height: usize, paint: impl Fn(usize, usize) -> [u8; 4]) -> Vec<u8> {
        let mut rgba = Vec::new();
        for y in 0..height {
            for x in 0..64 {
                rgba.extend_from_slice(&paint(x, y));
            }
        }
        rgba
    }

    fn pixel_of(preview: &[u8], figure_x: usize, figure_y: usize) -> [u8; 4] {
        let at = ((figure_y * SCALE as usize) * PREVIEW_WIDTH as usize
            + figure_x * SCALE as usize)
            * 4;
        [preview[at], preview[at + 1], preview[at + 2], preview[at + 3]]
    }

    #[test]
    fn parts_land_where_they_belong() {
        // Head red, body green, right arm blue, right leg yellow, the rest
        // transparent.
        let rgba = skin(64, |x, y| match (x, y) {
            (8..16, 8..16) => [255, 0, 0, 255],
            (20..28, 20..32) => [0, 255, 0, 255],
            (44..48, 20..32) => [0, 0, 255, 255],
            (4..8, 20..32) => [255, 255, 0, 255],
            _ => [0; 4],
        });
        let preview = preview(&rgba, 64, 64, false).unwrap();

        assert_eq!(preview.len(), (PREVIEW_WIDTH * PREVIEW_HEIGHT * 4) as usize);
        assert_eq!(pixel_of(&preview, 5, 3), [255, 0, 0, 255]); // head
        assert_eq!(pixel_of(&preview, 6, 10), [0, 255, 0, 255]); // body
        assert_eq!(pixel_of(&preview, 1, 10), [0, 0, 255, 255]); // arm
        assert_eq!(pixel_of(&preview, 5, 25), [255, 255, 0, 255]); // leg
        assert_eq!(pixel_of(&preview, 0, 0)[3], 0); // empty corner
    }

    #[test]
    fn the_hat_is_drawn_over_the_head() {
        let rgba = skin(64, |x, y| match (x, y) {
            (8..16, 8..16) => [255, 0, 0, 255],
            (40..48, 8..16) => [0, 0, 255, 255],
            _ => [0; 4],
        });
        let preview = preview(&rgba, 64, 64, false).unwrap();
        assert_eq!(pixel_of(&preview, 5, 3), [0, 0, 255, 255]);
    }

    #[test]
    fn old_skins_get_a_mirrored_left_arm() {
        // Only the first column of the right arm is coloured.
        let rgba = skin(32, |x, y| match (x, y) {
            (44, 20..32) => [9, 9, 9, 255],
            _ => [0; 4],
        });
        let preview = preview(&rgba, 64, 32, false).unwrap();
        assert_eq!(pixel_of(&preview, 0, 10), [9, 9, 9, 255]); // right arm, outer side
        assert_eq!(pixel_of(&preview, 15, 10), [9, 9, 9, 255]); // left arm, mirrored
        assert_eq!(pixel_of(&preview, 12, 10)[3], 0);
    }

    #[test]
    fn slim_arms_are_three_pixels_wide() {
        let rgba = skin(64, |x, y| match (x, y) {
            (44..48, 20..32) => [1, 2, 3, 255],
            _ => [0; 4],
        });
        let preview = preview(&rgba, 64, 64, true).unwrap();
        // The arm starts one pixel in from the edge of the figure.
        assert_eq!(pixel_of(&preview, 0, 10)[3], 0);
        assert_eq!(pixel_of(&preview, 1, 10), [1, 2, 3, 255]);
    }

    #[test]
    fn slim_skins_are_recognised_by_their_empty_arm_column() {
        let classic = skin(64, |_, _| [5, 5, 5, 255]);
        assert!(!is_slim(&classic, 64, 64));

        let slim = skin(64, |x, y| {
            if x == 55 && (20..32).contains(&y) { [0; 4] } else { [5, 5, 5, 255] }
        });
        assert!(is_slim(&slim, 64, 64));

        let old = skin(32, |_, _| [0; 4]);
        assert!(!is_slim(&old, 64, 32));
    }

    #[test]
    fn pictures_that_are_not_skins_give_nothing() {
        assert!(preview(&[0; 16], 2, 2, false).is_none());
        assert!(preview(&vec![0; 64 * 48 * 4], 64, 48, false).is_none());
        // Size does not match the bytes.
        assert!(preview(&[0; 100], 64, 64, false).is_none());
    }

    #[test]
    fn transparent_over_opaque_keeps_the_opaque_colour() {
        assert_eq!(blend([10, 20, 30, 255], [0, 0, 0, 0]), [10, 20, 30, 255]);
        assert_eq!(blend([0; 4], [0; 4]), [0; 4]);
        assert_eq!(blend([10, 20, 30, 255], [200, 100, 50, 255]), [200, 100, 50, 255]);
    }

    #[test]
    fn the_back_of_a_cape_is_cut_out() {
        // Red where the back of a cape is, blue elsewhere.
        let rgba = skin(32, |x, y| {
            if (1..11).contains(&x) && (1..17).contains(&y) {
                [255, 0, 0, 255]
            } else {
                [0, 0, 255, 255]
            }
        });
        let preview = cape_preview(&rgba, 64, 32).unwrap();

        assert_eq!(
            preview.len(),
            (CAPE_PREVIEW_WIDTH * CAPE_PREVIEW_HEIGHT * 4) as usize
        );
        // Every pixel of the preview is red.
        assert!(preview.chunks(4).all(|pixel| pixel == [255, 0, 0, 255]));
    }

    #[test]
    fn high_resolution_capes_and_other_pictures() {
        // A 128x64 cape is twice as big.
        let rgba = vec![9u8; 128 * 64 * 4];
        assert!(cape_preview(&rgba, 128, 64).is_some());
        assert!(cape_preview(&rgba, 128, 32).is_none());
        assert!(cape_preview(&[0; 16], 2, 2).is_none());
        assert!(cape_preview(&[], 0, 0).is_none());
    }

    #[test]
    fn data_urls_are_decoded() {
        assert_eq!(decode_data_url("data:image/png;base64,aGk="), Some(b"hi".to_vec()));
        assert_eq!(decode_data_url("data:text/plain,hi"), None);
        assert_eq!(decode_data_url("https://example.com/a.png"), None);
    }
}
