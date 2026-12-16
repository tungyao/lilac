//! Themeable options and colour resolution for the terminal view.

use gpui_kit::{Hsla, Rgba};

use crate::model::{ViewColor, ViewFlags};

/// A plain 8-bit RGB colour (kept independent from GPUI so options can be
/// constructed anywhere, including tests and config loading).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub struct Rgb {
    pub r: u8,
    pub g: u8,
    pub b: u8,
}

impl Rgb {
    pub const fn new(r: u8, g: u8, b: u8) -> Self {
        Self { r, g, b }
    }

    /// Build from a `0xRRGGBB` literal.
    pub const fn from_hex(hex: u32) -> Self {
        Self {
            r: ((hex >> 16) & 0xff) as u8,
            g: ((hex >> 8) & 0xff) as u8,
            b: (hex & 0xff) as u8,
        }
    }

    pub const fn to_hex(self) -> u32 {
        ((self.r as u32) << 16) | ((self.g as u32) << 8) | (self.b as u32)
    }

    /// Convert to a GPUI colour.
    pub fn to_hsla(self) -> Hsla {
        Hsla::from(Rgba {
            r: self.r as f32 / 255.0,
            g: self.g as f32 / 255.0,
            b: self.b as f32 / 255.0,
            a: 1.0,
        })
    }

    /// Linear blend towards `other` (`t = 0` keeps `self`, `t = 1` yields `other`).
    pub fn blend(self, other: Rgb, t: f32) -> Rgb {
        let t = t.clamp(0.0, 1.0);
        let mix = |a: u8, b: u8| -> u8 {
            (a as f32 + (b as f32 - a as f32) * t)
                .round()
                .clamp(0.0, 255.0) as u8
        };
        Rgb::new(
            mix(self.r, other.r),
            mix(self.g, other.g),
            mix(self.b, other.b),
        )
    }

    /// Perceived brightness in `0.0..=1.0`.
    pub fn luminance(self) -> f32 {
        (0.2126 * self.r as f32 + 0.7152 * self.g as f32 + 0.0722 * self.b as f32) / 255.0
    }
}

impl From<u32> for Rgb {
    fn from(hex: u32) -> Self {
        Rgb::from_hex(hex)
    }
}

impl From<[u8; 3]> for Rgb {
    fn from([r, g, b]: [u8; 3]) -> Self {
        Rgb::new(r, g, b)
    }
}

impl From<Rgb> for [u8; 3] {
    fn from(c: Rgb) -> Self {
        [c.r, c.g, c.b]
    }
}

impl From<lilac_term::Rgb> for Rgb {
    fn from(c: lilac_term::Rgb) -> Self {
        Rgb::new(c.r, c.g, c.b)
    }
}

impl From<Rgb> for lilac_term::Rgb {
    fn from(c: Rgb) -> Self {
        lilac_term::Rgb::new(c.r, c.g, c.b)
    }
}

/// Default 16-colour ANSI palette tuned for the white-purple Lavender Light
/// theme (readable on the light terminal background). Override through
/// [`TerminalViewOptions::palette`].
pub const DEFAULT_ANSI_PALETTE: [Rgb; 16] = [
    Rgb::from_hex(0x2A2440), // 0 black
    Rgb::from_hex(0xD6455D), // 1 red
    Rgb::from_hex(0x2E9E6B), // 2 green
    Rgb::from_hex(0xC7831A), // 3 yellow
    Rgb::from_hex(0x4B6BFB), // 4 blue
    Rgb::from_hex(0xA24BD8), // 5 magenta
    Rgb::from_hex(0x1E9AA8), // 6 cyan
    Rgb::from_hex(0xB8B0CC), // 7 white
    Rgb::from_hex(0x5A5370), // 8 bright black
    Rgb::from_hex(0xE85A72), // 9 bright red
    Rgb::from_hex(0x3BB57D), // 10 bright green
    Rgb::from_hex(0xE09A2E), // 11 bright yellow
    Rgb::from_hex(0x6684FF), // 12 bright blue
    Rgb::from_hex(0xB663E8), // 13 bright magenta
    Rgb::from_hex(0x2CB8C8), // 14 bright cyan
    Rgb::from_hex(0xFFFFFF), // 15 bright white
];

/// Default font family candidates, tried in order until one is installed.
pub const DEFAULT_FONT_FAMILIES: &[&str] = &[
    "Cascadia Mono",
    "Cascadia Code",
    "JetBrains Mono",
    "Consolas",
    "DejaVu Sans Mono",
    "Liberation Mono",
    "Menlo",
    "Monaco",
    "monospace",
];

/// Options controlling how [`crate::TerminalView`] renders and behaves.
#[derive(Clone, Debug, PartialEq)]
pub struct TerminalViewOptions {
    /// Preferred monospace font family. Empty means "pick the first installed
    /// family from [`DEFAULT_FONT_FAMILIES`]".
    pub font_family: String,
    /// Font size in logical pixels.
    pub font_size: f32,
    /// Row height as a multiple of `font_size`.
    pub line_height: f32,
    /// Default foreground colour.
    pub foreground: Rgb,
    /// Default background colour.
    pub background: Rgb,
    /// Cursor colour (block/bar/underline) and accent for the search bar.
    pub cursor: Rgb,
    /// Selection background colour.
    pub selection: Rgb,
    /// Background for matching search results.
    pub search_highlight: Rgb,
    /// Optional custom 16-colour ANSI palette.
    pub palette: Option<[Rgb; 16]>,
    /// Copy selection to the clipboard automatically when the mouse is released
    /// (off by default; opencode's "copy on select" behaviour can be enabled).
    pub copy_on_select: bool,
    /// Blink the cursor while focused.
    pub cursor_blink: bool,
}

impl Default for TerminalViewOptions {
    fn default() -> Self {
        Self {
            font_family: String::new(),
            font_size: 14.0,
            line_height: 1.4,
            foreground: Rgb::from_hex(0x1E1A2E),
            background: Rgb::from_hex(0xFAF8FF),
            cursor: Rgb::from_hex(0x6D4AFF),
            selection: Rgb::from_hex(0xDCD1FF),
            search_highlight: Rgb::from_hex(0xF5D98A),
            palette: None,
            copy_on_select: false,
            cursor_blink: true,
        }
    }
}

impl TerminalViewOptions {
    /// The effective 16-colour palette.
    pub fn resolved_palette(&self) -> [Rgb; 16] {
        self.palette.unwrap_or(DEFAULT_ANSI_PALETTE)
    }

    /// Resolve a semantic cell colour against the view's theme.
    pub(crate) fn resolve_color(&self, color: ViewColor) -> Rgb {
        let palette = self.resolved_palette();
        match color {
            ViewColor::DefaultFg => self.foreground,
            ViewColor::DefaultBg => self.background,
            ViewColor::Named(idx) => resolve_indexed(idx as usize, &palette),
            ViewColor::Rgb(r, g, b) => Rgb::new(r, g, b),
        }
    }

    /// Resolve foreground/background for a cell, applying dim and hidden.
    ///
    /// Inverse video is already resolved by the terminal core (foreground and
    /// background are swapped in the snapshot), so it is not applied again.
    pub(crate) fn resolve_cell_colors(
        &self,
        fg: ViewColor,
        bg: ViewColor,
        flags: ViewFlags,
    ) -> (Rgb, Rgb) {
        let mut fg = self.resolve_color(fg);
        let bg = self.resolve_color(bg);
        if flags.contains(ViewFlags::DIM) {
            fg = fg.blend(bg, 0.45);
        }
        if flags.contains(ViewFlags::HIDDEN) {
            fg = bg;
        }
        (fg, bg)
    }
}

/// Resolve an indexed colour (0..=255). 0..=15 use `palette`, 16..=231 the
/// 6×6×6 colour cube and 232..=255 the grayscale ramp.
pub(crate) fn resolve_indexed(idx: usize, palette: &[Rgb; 16]) -> Rgb {
    if idx < 16 {
        return palette[idx];
    }
    xterm_256(idx).unwrap_or(palette[7])
}

/// The standard xterm 256-colour values for indices >= 16.
pub(crate) fn xterm_256(idx: usize) -> Option<Rgb> {
    const CUBE: [u8; 6] = [0, 95, 135, 175, 215, 255];
    match idx {
        16..=231 => {
            let i = idx - 16;
            let r = CUBE[i / 36 % 6];
            let g = CUBE[i / 6 % 6];
            let b = CUBE[i % 6];
            Some(Rgb::new(r, g, b))
        }
        232..=255 => {
            let level = (8 + 10 * (idx - 232)) as u8;
            Some(Rgb::new(level, level, level))
        }
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rgb_hex_round_trip() {
        let c = Rgb::from_hex(0x6D4AFF);
        assert_eq!(c, Rgb::new(0x6d, 0x4a, 0xff));
        assert_eq!(c.to_hex(), 0x6D4AFF);
        assert_eq!(c, 0x6D4AFFu32.into());
        assert_eq!(c, [0x6d, 0x4a, 0xff].into());
        let term: lilac_term::Rgb = c.into();
        assert_eq!(Rgb::from(term), c);
    }

    #[test]
    fn rgb_blend_endpoints_and_midpoint() {
        let a = Rgb::new(0, 0, 0);
        let b = Rgb::new(200, 100, 50);
        assert_eq!(a.blend(b, 0.0), a);
        assert_eq!(a.blend(b, 1.0), b);
        assert_eq!(a.blend(b, 0.5), Rgb::new(100, 50, 25));
    }

    #[test]
    fn xterm_color_cube_and_grayscale() {
        assert_eq!(xterm_256(16), Some(Rgb::new(0, 0, 0)));
        assert_eq!(xterm_256(231), Some(Rgb::new(255, 255, 255)));
        // 196 = pure red in the 6x6x6 cube: r=5, g=0, b=0
        assert_eq!(xterm_256(196), Some(Rgb::new(255, 0, 0)));
        // 21 = 16 + (0,1,0): blueish
        assert_eq!(xterm_256(21), Some(Rgb::new(0, 0, 255)));
        assert_eq!(xterm_256(232), Some(Rgb::new(8, 8, 8)));
        assert_eq!(xterm_256(255), Some(Rgb::new(238, 238, 238)));
        assert_eq!(xterm_256(15), None);
    }

    #[test]
    fn resolve_indexed_uses_palette_for_low_indices() {
        let palette = DEFAULT_ANSI_PALETTE;
        assert_eq!(resolve_indexed(1, &palette), palette[1]);
        assert_eq!(resolve_indexed(7, &palette), palette[7]);
        assert_eq!(resolve_indexed(196, &palette), Rgb::new(255, 0, 0));
        assert_eq!(resolve_indexed(232, &palette), Rgb::new(8, 8, 8));
    }

    #[test]
    fn resolve_cell_colors_defaults_dim_hidden() {
        let opts = TerminalViewOptions::default();
        let (fg, bg) =
            opts.resolve_cell_colors(ViewColor::DefaultFg, ViewColor::DefaultBg, ViewFlags::NONE);
        assert_eq!((fg, bg), (opts.foreground, opts.background));

        // Inverse is applied by the core: fg/bg roles arrive swapped.
        let (fg, bg) =
            opts.resolve_cell_colors(ViewColor::DefaultBg, ViewColor::DefaultFg, ViewFlags::NONE);
        assert_eq!(fg, opts.background);
        assert_eq!(bg, opts.foreground);

        let (dim_fg, _) = opts.resolve_cell_colors(
            ViewColor::Rgb(255, 255, 255),
            ViewColor::Rgb(0, 0, 0),
            ViewFlags::DIM,
        );
        assert!(dim_fg.r < 200 && dim_fg.r > 100, "dim_fg = {dim_fg:?}");

        let (hidden_fg, bg) = opts.resolve_cell_colors(
            ViewColor::Rgb(255, 0, 0),
            ViewColor::Rgb(0, 255, 0),
            ViewFlags::HIDDEN,
        );
        assert_eq!(hidden_fg, bg);
    }

    #[test]
    fn palette_override_is_used() {
        let mut opts = TerminalViewOptions::default();
        let mut pal = DEFAULT_ANSI_PALETTE;
        pal[4] = Rgb::new(1, 2, 3);
        opts.palette = Some(pal);
        assert_eq!(opts.resolved_palette()[4], Rgb::new(1, 2, 3));
        assert_eq!(opts.resolve_color(ViewColor::Named(4)), Rgb::new(1, 2, 3));
    }
}
