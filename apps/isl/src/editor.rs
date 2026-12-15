//! The drawing board of the skin editor.
//!
//! A skin is a 64x64 picture. `Canvas` holds its pixels and the tools that
//! change them, with undo and redo. Nothing here knows about windows, so it
//! can be tested on its own.

/// Width and height of a skin picture.
pub const SIZE: usize = 64;
/// How many steps can be undone.
const MAX_HISTORY: usize = 50;

const BYTES: usize = SIZE * SIZE * 4;

pub type Color = [u8; 4];

pub struct Canvas {
    rgba: Vec<u8>,
    undo: Vec<Vec<u8>>,
    redo: Vec<Vec<u8>>,
}

impl Canvas {
    /// An empty, fully transparent skin.
    pub fn blank() -> Self {
        Self {
            rgba: vec![0; BYTES],
            undo: Vec::new(),
            redo: Vec::new(),
        }
    }

    /// Starts from an existing skin picture. Old 64x32 skins are turned into
    /// the 64x64 layout, which has room for the left arm and leg.
    pub fn from_texture(rgba: &[u8], width: u32, height: u32) -> Option<Self> {
        let (width, height) = (width as usize, height as usize);
        if width != SIZE
            || !(height == 32 || height == SIZE)
            || rgba.len() != width * height * 4
        {
            return None;
        }

        let mut canvas = Self::blank();
        canvas.rgba[..rgba.len()].copy_from_slice(rgba);
        if height == 32 {
            canvas.convert_old_layout();
        }
        Some(canvas)
    }

    pub fn rgba(&self) -> &[u8] {
        &self.rgba
    }

    pub fn pixel(&self, x: usize, y: usize) -> Color {
        let at = (y * SIZE + x) * 4;
        [self.rgba[at], self.rgba[at + 1], self.rgba[at + 2], self.rgba[at + 3]]
    }

    /// Call before a stroke or a fill, so it can be undone as one step.
    pub fn begin_stroke(&mut self) {
        self.undo.push(self.rgba.clone());
        if self.undo.len() > MAX_HISTORY {
            self.undo.remove(0);
        }
        self.redo.clear();
    }

    pub fn can_undo(&self) -> bool {
        !self.undo.is_empty()
    }

    pub fn can_redo(&self) -> bool {
        !self.redo.is_empty()
    }

    pub fn undo(&mut self) -> bool {
        let Some(previous) = self.undo.pop() else {
            return false;
        };
        self.redo.push(std::mem::replace(&mut self.rgba, previous));
        true
    }

    pub fn redo(&mut self) -> bool {
        let Some(next) = self.redo.pop() else {
            return false;
        };
        self.undo.push(std::mem::replace(&mut self.rgba, next));
        true
    }

    /// Paints one pixel. Anything outside the picture is ignored.
    pub fn set(&mut self, x: usize, y: usize, color: Color) {
        if x < SIZE && y < SIZE {
            let at = (y * SIZE + x) * 4;
            self.rgba[at..at + 4].copy_from_slice(&color);
        }
    }

    /// Paints a straight line, so fast mouse moves leave no gaps.
    pub fn line(&mut self, from: (usize, usize), to: (usize, usize), color: Color) {
        let (mut x, mut y) = (from.0 as i32, from.1 as i32);
        let (end_x, end_y) = (to.0 as i32, to.1 as i32);
        let (dx, dy) = ((end_x - x).abs(), -(end_y - y).abs());
        let (step_x, step_y) = (if x < end_x { 1 } else { -1 }, if y < end_y { 1 } else { -1 });
        let mut error = dx + dy;

        loop {
            self.set(x as usize, y as usize, color);
            if x == end_x && y == end_y {
                break;
            }
            let doubled = 2 * error;
            if doubled >= dy {
                error += dy;
                x += step_x;
            }
            if doubled <= dx {
                error += dx;
                y += step_y;
            }
        }
    }

    /// Fills the area of one colour that touches the pixel.
    pub fn fill(&mut self, x: usize, y: usize, color: Color) {
        if x >= SIZE || y >= SIZE {
            return;
        }
        let target = self.pixel(x, y);
        if target == color {
            return;
        }

        let mut open = vec![(x, y)];
        while let Some((x, y)) = open.pop() {
            if self.pixel(x, y) != target {
                continue;
            }
            self.set(x, y, color);

            if x > 0 {
                open.push((x - 1, y));
            }
            if x + 1 < SIZE {
                open.push((x + 1, y));
            }
            if y > 0 {
                open.push((x, y - 1));
            }
            if y + 1 < SIZE {
                open.push((x, y + 1));
            }
        }
    }

    /// Fills the lower half of an old skin the way Minecraft does: the left
    /// arm and leg are the right ones turned around.
    fn convert_old_layout(&mut self) {
        // (x, y, offset x, offset y, width, height) of each piece, every
        // piece is mirrored left to right.
        const PIECES: [(usize, usize, i32, i32, usize, usize); 12] = [
            (4, 16, 16, 32, 4, 4),
            (8, 16, 16, 32, 4, 4),
            (0, 20, 24, 32, 4, 12),
            (4, 20, 16, 32, 4, 12),
            (8, 20, 8, 32, 4, 12),
            (12, 20, 16, 32, 4, 12),
            (44, 16, -8, 32, 4, 4),
            (48, 16, -8, 32, 4, 4),
            (40, 20, 0, 32, 4, 12),
            (44, 20, -8, 32, 4, 12),
            (48, 20, -16, 32, 4, 12),
            (52, 20, -8, 32, 4, 12),
        ];

        for (x, y, offset_x, offset_y, width, height) in PIECES {
            for row in 0..height {
                for column in 0..width {
                    let color = self.pixel(x + column, y + row);
                    let to_x = (x + width - 1 - column) as i32 + offset_x;
                    let to_y = (y + row) as i32 + offset_y;
                    self.set(to_x as usize, to_y as usize, color);
                }
            }
        }
    }
}

/// Reads `#rrggbb` or `rrggbb` as an opaque colour.
pub fn parse_hex(text: &str) -> Option<Color> {
    let digits = text.trim().trim_start_matches('#');
    if digits.len() != 6 || !digits.chars().all(|c| c.is_ascii_hexdigit()) {
        return None;
    }

    let channel = |at: usize| u8::from_str_radix(&digits[at..at + 2], 16).ok();
    Some([channel(0)?, channel(2)?, channel(4)?, 255])
}

#[cfg(test)]
mod tests {
    use super::*;

    const RED: Color = [255, 0, 0, 255];
    const BLUE: Color = [0, 0, 255, 255];

    #[test]
    fn painting_and_undoing() {
        let mut canvas = Canvas::blank();
        assert!(!canvas.can_undo());

        canvas.begin_stroke();
        canvas.set(3, 4, RED);
        assert_eq!(canvas.pixel(3, 4), RED);

        assert!(canvas.undo());
        assert_eq!(canvas.pixel(3, 4), [0; 4]);
        assert!(canvas.can_redo());

        assert!(canvas.redo());
        assert_eq!(canvas.pixel(3, 4), RED);

        // A new stroke makes the redo steps obsolete.
        assert!(canvas.undo());
        canvas.begin_stroke();
        assert!(!canvas.can_redo());
    }

    #[test]
    fn painting_outside_the_picture_is_ignored() {
        let mut canvas = Canvas::blank();
        canvas.set(64, 0, RED);
        canvas.set(0, 99, RED);
        canvas.fill(70, 70, RED);
        assert!(canvas.rgba().iter().all(|byte| *byte == 0));
    }

    #[test]
    fn lines_have_no_gaps() {
        let mut canvas = Canvas::blank();
        canvas.line((0, 0), (10, 4), RED);

        // Every column between the ends has a painted pixel.
        for x in 0..=10 {
            assert!((0..=4).any(|y| canvas.pixel(x, y) == RED), "gap at {x}");
        }
        assert_eq!(canvas.pixel(0, 0), RED);
        assert_eq!(canvas.pixel(10, 4), RED);

        // And it works backwards, and for a single point.
        canvas.line((20, 20), (15, 20), BLUE);
        assert!((15..=20).all(|x| canvas.pixel(x, 20) == BLUE));
        canvas.line((30, 30), (30, 30), BLUE);
        assert_eq!(canvas.pixel(30, 30), BLUE);
    }

    #[test]
    fn fill_stays_inside_its_area() {
        let mut canvas = Canvas::blank();
        // A closed box of blue with an empty inside.
        for i in 10..=20 {
            canvas.set(i, 10, BLUE);
            canvas.set(i, 20, BLUE);
            canvas.set(10, i, BLUE);
            canvas.set(20, i, BLUE);
        }

        canvas.fill(15, 15, RED);
        assert_eq!(canvas.pixel(15, 15), RED);
        assert_eq!(canvas.pixel(11, 19), RED);
        assert_eq!(canvas.pixel(10, 10), BLUE);
        assert_eq!(canvas.pixel(5, 5), [0; 4]);

        // Filling with the colour that is already there changes nothing.
        let before = canvas.rgba().to_vec();
        canvas.fill(15, 15, RED);
        assert_eq!(canvas.rgba(), before.as_slice());
    }

    #[test]
    fn old_skins_get_their_left_leg_and_arm() {
        // The right leg's front face: four columns of different colours.
        let mut old = vec![0u8; 64 * 32 * 4];
        for row in 0..12 {
            for column in 0..4 {
                let at = ((20 + row) * 64 + 4 + column) * 4;
                old[at..at + 4].copy_from_slice(&[10 * (column as u8 + 1), 0, 0, 255]);
            }
        }
        // The right arm's front face.
        for row in 0..12 {
            for column in 0..4 {
                let at = ((20 + row) * 64 + 44 + column) * 4;
                old[at..at + 4].copy_from_slice(&[0, 10 * (column as u8 + 1), 0, 255]);
            }
        }

        let canvas = Canvas::from_texture(&old, 64, 32).unwrap();
        // The left leg's front face is at (20, 52), mirrored.
        assert_eq!(canvas.pixel(20, 52), [40, 0, 0, 255]);
        assert_eq!(canvas.pixel(23, 63), [10, 0, 0, 255]);
        // The left arm's front face is at (36, 52), mirrored.
        assert_eq!(canvas.pixel(36, 52), [0, 40, 0, 255]);
        assert_eq!(canvas.pixel(39, 63), [0, 10, 0, 255]);
        // The upper half stays where it was.
        assert_eq!(canvas.pixel(4, 20), [10, 0, 0, 255]);
    }

    #[test]
    fn only_skin_sized_pictures_are_accepted() {
        assert!(Canvas::from_texture(&vec![0; 64 * 64 * 4], 64, 64).is_some());
        assert!(Canvas::from_texture(&vec![0; 64 * 32 * 4], 64, 32).is_some());
        assert!(Canvas::from_texture(&vec![0; 32 * 32 * 4], 32, 32).is_none());
        assert!(Canvas::from_texture(&[0; 10], 64, 64).is_none());
    }

    #[test]
    fn hex_colours() {
        assert_eq!(parse_hex("#ff8000"), Some([255, 128, 0, 255]));
        assert_eq!(parse_hex(" 00FF7f "), Some([0, 255, 127, 255]));
        assert_eq!(parse_hex("#fff"), None);
        assert_eq!(parse_hex("zzzzzz"), None);
        assert_eq!(parse_hex(""), None);
    }
}
