//! Pure text helpers shared by rendering.

use crate::model::ViewCell;

/// The string drawn for a cell: hidden cells, wide spacers and empty/control
/// cells become a single space so every grid column keeps one shaped glyph.
pub(crate) fn cell_glyph(cell: &ViewCell) -> &str {
    if cell.flags.hidden_or_spacer()
        || cell.ch.is_empty()
        || cell.ch.chars().all(|c| c.is_control())
    {
        " "
    } else {
        cell.ch.as_str()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::{ViewCell, ViewColor, ViewFlags};

    fn cell(ch: &str) -> ViewCell {
        ViewCell {
            ch: ch.to_string(),
            fg: ViewColor::DefaultFg,
            bg: ViewColor::DefaultBg,
            flags: ViewFlags::NONE,
        }
    }

    #[test]
    fn glyph_replaces_hidden_and_spacer() {
        let mut c = cell("x");
        assert_eq!(cell_glyph(&c), "x");
        c.flags = ViewFlags::WIDE_SPACER;
        assert_eq!(cell_glyph(&c), " ");
        c.flags = ViewFlags::HIDDEN;
        assert_eq!(cell_glyph(&c), " ");
        let mut empty = cell("");
        assert_eq!(cell_glyph(&empty), " ");
        empty.ch = "\n".into();
        assert_eq!(cell_glyph(&empty), " ");
    }

    #[test]
    fn glyph_keeps_wide_chars_and_combining() {
        let c = cell("你");
        assert_eq!(cell_glyph(&c), "你");
        let mut combined = cell("e\u{301}");
        combined.flags = ViewFlags::WIDE;
        assert_eq!(cell_glyph(&combined), "e\u{301}");
    }
}
