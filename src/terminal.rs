use crate::sys;
use std::num::NonZeroU16;

const MAX_TERMINAL_DIMENSION: u16 = 10_000;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum TerminalType {
    Xterm256,
    Ansi16,
    Linux,
    Fallback,
    Vtnt,
    Vt220,
    Vt100Ascii,
    TrueColor,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) struct TerminalSize {
    width: NonZeroU16,
    height: NonZeroU16,
}

impl TerminalSize {
    pub(crate) const fn new(width: u16, height: u16) -> Self {
        if width == 0
            || height == 0
            || width > MAX_TERMINAL_DIMENSION
            || height > MAX_TERMINAL_DIMENSION
        {
            panic!("terminal dimensions must be between 1 and 10000");
        }

        let (Some(width), Some(height)) = (NonZeroU16::new(width), NonZeroU16::new(height)) else {
            panic!("terminal dimensions must be non-zero");
        };

        Self { width, height }
    }

    pub(crate) fn try_new(width: i32, height: i32) -> Option<Self> {
        let width = u16::try_from(width).ok()?;
        let height = u16::try_from(height).ok()?;
        if width == 0
            || height == 0
            || width > MAX_TERMINAL_DIMENSION
            || height > MAX_TERMINAL_DIMENSION
        {
            return None;
        }
        let width = NonZeroU16::new(width)?;
        let height = NonZeroU16::new(height)?;

        Some(Self { width, height })
    }

    pub(crate) const fn width(self) -> i32 {
        self.width.get() as i32
    }

    pub(crate) const fn height(self) -> i32 {
        self.height.get() as i32
    }
}

impl Default for TerminalSize {
    fn default() -> Self {
        Self::new(80, 24)
    }
}

/// What the picture is drawn on.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum Canvas {
    Terminal(TerminalSize),
    /// A pipe or a file. It has no edges to keep inside of, so a picture can be
    /// as large as the user asks for.
    Endless,
}

impl Canvas {
    /// The canvas behind stdout.
    pub(crate) fn local() -> Self {
        sys::stdout_terminal_size()
            .and_then(|(width, height)| TerminalSize::try_new(width, height))
            .map_or(Self::Endless, Self::Terminal)
    }

    /// The size to lay the picture out for.
    pub(crate) fn size(self) -> TerminalSize {
        match self {
            Self::Terminal(size) => size,
            Self::Endless => TerminalSize::default(),
        }
    }
}

/// Terminals with 256 colours that go by a name of their own.
const OWN_NAMES: [&str; 5] = ["alacritty", "contour", "foot", "rio", "wezterm"];

/// Which palette suits a terminal, going by what it says about itself: its
/// `TERM` name, and `COLORTERM`, which only reaches local programs.
///
/// 24-bit colour is not chosen here. The 256 colours look much the same in fewer
/// bytes, and what is between us and the terminal may not know the longer
/// sequences. Who wants them has `--truecolor`.
pub(crate) fn detect_terminal_type(
    term: Option<&str>,
    colorterm: Option<&str>,
    size: TerminalSize,
) -> TerminalType {
    let term = term.unwrap_or_default().to_ascii_lowercase();

    if term.contains("256color") || term.contains("xterm") || term.contains("toaru") {
        TerminalType::Xterm256
    } else if term.contains("linux") {
        TerminalType::Linux
    } else if term.contains("vtnt") || term.contains("cygwin") {
        TerminalType::Vtnt
    } else if term.contains("vt220") || term == "dumb" {
        TerminalType::Vt220
    } else if term.contains("fallback") {
        TerminalType::Fallback
    } else if term.contains("rxvt") {
        TerminalType::Linux
    } else if term.contains("vt100") && size.width() == 40 {
        TerminalType::Vt100Ascii
    } else if term.starts_with("st") || OWN_NAMES.iter().any(|name| term.starts_with(name)) {
        TerminalType::Xterm256
    } else if term.starts_with("truecolor") {
        TerminalType::TrueColor
    } else if matches!(colorterm, Some("truecolor" | "24bit")) {
        // Unknown by name, but whoever has 24-bit colour has the 256 as well.
        TerminalType::Xterm256
    } else {
        TerminalType::Ansi16
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn detect(term: &str) -> TerminalType {
        detect_terminal_type(Some(term), None, TerminalSize::new(80, 24))
    }

    #[test]
    fn terminals_are_recognised_by_name() {
        for (term, expected) in [
            ("xterm", TerminalType::Xterm256),
            ("XTERM-256COLOR", TerminalType::Xterm256),
            ("xterm-kitty", TerminalType::Xterm256),
            ("screen-256color", TerminalType::Xterm256),
            ("tmux-256color", TerminalType::Xterm256),
            ("st-256color", TerminalType::Xterm256),
            // 256 colours count for more than the name in front of them.
            ("rxvt-unicode-256color", TerminalType::Xterm256),
            ("rxvt-unicode", TerminalType::Linux),
            ("alacritty", TerminalType::Xterm256),
            ("contour-latest", TerminalType::Xterm256),
            ("foot-extra", TerminalType::Xterm256),
            ("rio", TerminalType::Xterm256),
            ("wezterm", TerminalType::Xterm256),
            ("linux", TerminalType::Linux),
            ("vtnt", TerminalType::Vtnt),
            ("fallback", TerminalType::Fallback),
            ("truecolor", TerminalType::TrueColor),
            // No colours, and at most 16.
            ("vt220", TerminalType::Vt220),
            ("dumb", TerminalType::Vt220),
            ("screen", TerminalType::Ansi16),
            ("ansi", TerminalType::Ansi16),
        ] {
            assert_eq!(detect(term), expected, "{term}");
        }

        assert_eq!(
            detect_terminal_type(None, None, TerminalSize::new(80, 24)),
            TerminalType::Ansi16
        );
    }

    #[test]
    fn only_a_vt100_of_40_columns_gets_narrow_cells() {
        assert_eq!(
            detect_terminal_type(Some("vt100"), None, TerminalSize::new(40, 24)),
            TerminalType::Vt100Ascii
        );
        assert_eq!(detect("vt100"), TerminalType::Ansi16);
    }

    #[test]
    fn colorterm_speaks_for_terminals_without_a_known_name() {
        for (term, colorterm, expected) in [
            ("brand-new", "truecolor", TerminalType::Xterm256),
            ("brand-new", "24bit", TerminalType::Xterm256),
            ("brand-new", "yes", TerminalType::Ansi16),
            ("linux", "truecolor", TerminalType::Linux),
            ("dumb", "truecolor", TerminalType::Vt220),
        ] {
            assert_eq!(
                detect_terminal_type(Some(term), Some(colorterm), TerminalSize::new(80, 24)),
                expected,
                "{term} with COLORTERM={colorterm}"
            );
        }
    }

    #[test]
    fn terminal_size_defaults_to_standard_dimensions() {
        assert_eq!(TerminalSize::default(), TerminalSize::new(80, 24));
        assert_eq!(TerminalSize::new(80, 24).width(), 80);
        assert_eq!(TerminalSize::new(80, 24).height(), 24);
        assert_eq!(
            TerminalSize::try_new(80, 24),
            Some(TerminalSize::new(80, 24))
        );
        assert_eq!(TerminalSize::try_new(0, 24), None);
        assert_eq!(TerminalSize::try_new(80, -1), None);
        assert_eq!(
            TerminalSize::try_new(MAX_TERMINAL_DIMENSION as i32, MAX_TERMINAL_DIMENSION as i32),
            Some(TerminalSize::new(
                MAX_TERMINAL_DIMENSION,
                MAX_TERMINAL_DIMENSION
            ))
        );
        assert_eq!(
            TerminalSize::try_new(MAX_TERMINAL_DIMENSION as i32 + 1, 24),
            None
        );
        assert_eq!(TerminalSize::try_new(80, i32::MAX), None);
    }
}
