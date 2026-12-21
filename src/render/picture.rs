//! What the animation looks like, whatever terminal shows it: the 64x64
//! frames, the sky around them, and the rainbow tail that continues past
//! their left edge.

use crate::animation::{FRAME_HEIGHT, FRAME_WIDTH, FrameSymbol, frame_row};
use std::ops::Range;

const ROWS: Range<i32> = 0..FRAME_HEIGHT as i32;
const COLUMNS: Range<i32> = 0..FRAME_WIDTH as i32;

/// The rows the tail leaves the frame on, from the wave's crest to its trough.
const TAIL_ROWS: Range<i32> = 24..43;
/// The tail is a square wave of steps this wide.
const TAIL_STEP: i32 = 8;

/// Calls `draw` for each run of cells in `columns` of row `y`, left to right,
/// with the symbol they share and their number. Neighbouring runs may repeat a
/// symbol. The sky is a single run on either side, so the work follows the
/// detail in the picture rather than the size of the terminal.
#[inline]
pub(super) fn for_each_run(
    frame_index: usize,
    y: i32,
    columns: Range<i32>,
    mut draw: impl FnMut(FrameSymbol, usize),
) {
    let Range { start, end } = columns;
    let mut draw_span = |symbol, from: i32, to: i32| {
        if from < to {
            draw(symbol, (to - from) as usize);
        }
    };

    if !ROWS.contains(&y) {
        draw_span(FrameSymbol::BACKGROUND, start, end);
        return;
    }

    let tail_end = end.min(COLUMNS.start);
    let mut x = start;
    if TAIL_ROWS.contains(&y) {
        while x < tail_end {
            let step_end = (3 - tail_step(x) * TAIL_STEP).min(tail_end);
            draw_span(tail_symbol(frame_index, y, x), x, step_end);
            x = step_end;
        }
    } else {
        draw_span(FrameSymbol::BACKGROUND, x, tail_end);
    }

    x = start.max(COLUMNS.start);
    let frame_end = end.min(COLUMNS.end);
    let row = frame_row(frame_index, y as usize);
    while x < frame_end {
        let symbol = row[x as usize];
        let run_end = row[x as usize..frame_end as usize]
            .iter()
            .position(|&cell| cell != symbol)
            .map_or(frame_end, |count| x + count as i32);
        draw_span(FrameSymbol::from_byte(symbol), x, run_end);
        x = run_end;
    }

    draw_span(FrameSymbol::BACKGROUND, start.max(COLUMNS.end), end);
}

/// The step of the tail that column `x` (left of the frame) belongs to,
/// counted from the frame outwards.
const fn tail_step(x: i32) -> i32 {
    (2 - x) / TAIL_STEP
}

/// The rainbow behind the frame: neighbouring steps are one row apart, and
/// they trade places every other frame.
fn tail_symbol(frame_index: usize, y: i32, x: i32) -> FrameSymbol {
    const RAINBOW: [FrameSymbol; 20] = [
        FrameSymbol::BACKGROUND,
        FrameSymbol::BACKGROUND,
        FrameSymbol::RED,
        FrameSymbol::RED,
        FrameSymbol::ORANGE,
        FrameSymbol::ORANGE,
        FrameSymbol::ORANGE,
        FrameSymbol::YELLOW,
        FrameSymbol::YELLOW,
        FrameSymbol::YELLOW,
        FrameSymbol::GREEN,
        FrameSymbol::GREEN,
        FrameSymbol::GREEN,
        FrameSymbol::BLUE,
        FrameSymbol::BLUE,
        FrameSymbol::INDIGO,
        FrameSymbol::INDIGO,
        FrameSymbol::INDIGO,
        FrameSymbol::BACKGROUND,
        FrameSymbol::BACKGROUND,
    ];

    let raised = (tail_step(x) + frame_index as i32 / 2) % 2;
    RAINBOW
        .get((y - TAIL_ROWS.start + 1 + raised) as usize)
        .copied()
        .unwrap_or(FrameSymbol::BACKGROUND)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::animation::frame_count;

    fn cells(frame_index: usize, y: i32, columns: Range<i32>) -> Vec<FrameSymbol> {
        let mut cells = Vec::new();
        for_each_run(frame_index, y, columns, |symbol, count| {
            assert_ne!(count, 0);
            cells.extend(std::iter::repeat_n(symbol, count));
        });
        cells
    }

    #[test]
    fn a_crop_shows_the_same_cells_as_the_whole_row() {
        const WIDE: Range<i32> = -40..90;

        for frame_index in 0..frame_count() {
            for y in -2..66 {
                let whole = cells(frame_index, y, WIDE);
                assert_eq!(whole.len(), WIDE.len());

                for columns in [-33..-7, -20..0, -3..5, 0..64, 10..11, 60..70, 64..90, 5..5] {
                    let crop =
                        (columns.start - WIDE.start) as usize..(columns.end - WIDE.start) as usize;
                    assert_eq!(cells(frame_index, y, columns), whole[crop]);
                }
            }
        }
    }
}
