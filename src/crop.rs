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
        let Range { start, end } = middle_of(frame_size, size);
        Self {
            min: Some(start),
            max: Some(end),
        }
    }

    /// The range, if the terminal has no say in it.
    pub(crate) fn known_range(self) -> Option<Range<i32>> {
        Some(self.min?..self.max?)
    }

    /// The cells that were asked for. Where the user gave no edge, the one that
    /// fills `room` cells applies.
    pub(crate) fn resolve(self, frame_size: usize, room: i32) -> Range<i32> {
        let automatic = middle_of(frame_size, room);
        self.min.unwrap_or(automatic.start)..self.max.unwrap_or(automatic.end)
    }

    /// The cells to show where nothing outside of `room` can be seen. One edge
    /// alone only takes away from what would be shown without it. Of a range
    /// that was given whole and is too large, the middle is left.
    pub(crate) fn fit(self, frame_size: usize, room: i32) -> Range<i32> {
        if let Some(Range { start, end }) = self.known_range() {
            let excess = (end - start - room).max(0);
            let start = start + excess / 2;
            return start..end.min(start + room);
        }

        let Range { start, end } = middle_of(frame_size, room);
        self.min.map_or(start, |min| min.max(start))..self.max.map_or(end, |max| max.min(end))
    }
}

fn middle_of(frame_size: usize, size: i32) -> Range<i32> {
    let frame_size = frame_size as i32;
    (frame_size - size) / 2..(frame_size + size) / 2
}

#[cfg(test)]
mod tests {
    use super::*;

    const FRAME: usize = 64;

    #[test]
    fn a_size_is_centred_on_the_frame() {
        let crop = AxisCrop::centered(FRAME, 24);

        assert_eq!(crop.known_range(), Some(20..44));
        assert_eq!(crop.resolve(FRAME, 40), 20..44);
    }

    #[test]
    fn an_edge_that_is_not_given_follows_the_room() {
        for (min, max, expected) in [
            (None, None, 12..52),
            (Some(20), None, 20..52),
            (None, Some(45), 12..45),
        ] {
            let crop = AxisCrop { min, max };

            assert_eq!(crop.known_range(), None);
            assert_eq!(crop.resolve(FRAME, 40), expected);
        }
        assert_eq!(AxisCrop::default().resolve(FRAME, 100), -18..82);
    }

    #[test]
    fn a_picture_never_takes_more_room_than_there_is() {
        for (min, max, expected) in [
            (None, None, 12..52),
            // One edge that takes something away, and one that does not.
            (Some(20), None, 20..52),
            (Some(0), None, 12..52),
            (None, Some(45), 12..45),
            (None, Some(64), 12..52),
            // A whole range that fits, wherever it is, and larger ones.
            (Some(-40), Some(0), -40..0),
            (Some(-18), Some(82), 12..52),
            (Some(0), Some(41), 0..40),
        ] {
            assert_eq!(AxisCrop { min, max }.fit(FRAME, 40), expected);
        }

        let beyond = AxisCrop {
            min: Some(60),
            max: None,
        };
        assert!(beyond.fit(FRAME, 40).is_empty());
        assert!(AxisCrop::centered(FRAME, 24).fit(FRAME, 0).is_empty());
    }
}
