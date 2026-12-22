//! Which part of the animation is shown, in cells of its frames. Cells outside
//! the frames exist too: they show the sky and the rainbow's tail.

use std::ops::Range;

/// What the user asked for. The rest follows from the terminal.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub(crate) struct Crop {
    pub(crate) rows: AxisCrop,
    pub(crate) cols: AxisCrop,
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub(crate) struct AxisCrop {
    pub(crate) min: Option<i32>,
    pub(crate) max: Option<i32>,
}

impl AxisCrop {
    /// `size` cells around the middle of the frame.
    pub(crate) fn centered(frame_size: usize, size: i32) -> Self {
        let Range { start, end } = centered(frame_size, size);
        Self {
            min: Some(start),
            max: Some(end),
        }
    }

    /// The range, if the terminal has no say in it.
    pub(crate) fn known_range(self) -> Option<Range<i32>> {
        Some(self.min?..self.max?)
    }

    /// The cells to show on a terminal that has room for `room` of them.
    pub(crate) fn resolve(self, frame_size: usize, room: i32) -> Range<i32> {
        let automatic = centered(frame_size, room);
        self.min.unwrap_or(automatic.start)..self.max.unwrap_or(automatic.end)
    }
}

fn centered(frame_size: usize, size: i32) -> Range<i32> {
    let frame_size = frame_size as i32;
    (frame_size - size) / 2..(frame_size + size) / 2
}

#[cfg(test)]
mod tests {
    use super::*;

    const FRAME: usize = 64;

    #[test]
    fn without_a_crop_the_middle_of_the_frame_fills_the_terminal() {
        let crop = AxisCrop::default();

        assert_eq!(crop.known_range(), None);
        assert_eq!(crop.resolve(FRAME, 40), 12..52);
        assert_eq!(crop.resolve(FRAME, 100), -18..82);
    }

    #[test]
    fn an_edge_that_is_not_given_follows_the_terminal() {
        let min_only = AxisCrop {
            min: Some(20),
            max: None,
        };
        let max_only = AxisCrop {
            min: None,
            max: Some(45),
        };

        assert_eq!(min_only.resolve(FRAME, 40), 20..52);
        assert_eq!(max_only.resolve(FRAME, 40), 12..45);
        assert_eq!(min_only.known_range(), None);
        assert_eq!(max_only.known_range(), None);
    }

    #[test]
    fn a_size_is_centred_on_the_frame() {
        let crop = AxisCrop::centered(FRAME, 24);

        assert_eq!(crop.known_range(), Some(20..44));
        assert_eq!(crop.resolve(FRAME, 40), 20..44);
    }
}
