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

/// The symbol of a single cell.
#[inline]
pub(super) fn symbol_at(frame_index: usize, y: i32, x: i32) -> FrameSymbol {
    if !ROWS.contains(&y) || x >= COLUMNS.end {
        FrameSymbol::BACKGROUND
    } else if x >= COLUMNS.start {
        FrameSymbol::from_byte(frame_row(frame_index, y as usize)[x as usize])
    } else if TAIL_ROWS.contains(&y) {
        tail_symbol(frame_index, y, x)
    } else {
        FrameSymbol::BACKGROUND
    }
}

/// Calls `draw` for each run of cells in `columns` of row `y` that take on the
/// same new symbol between two frames, with the column it starts at, the
/// symbol and the number of cells.
#[inline]
pub(super) fn for_each_change(
    from: usize,
    to: usize,
    y: i32,
    columns: Range<i32>,
    mut draw: impl FnMut(i32, FrameSymbol, usize),
) {
    let mut run: Option<(i32, FrameSymbol)> = None;
    let mut finish = |run: Option<(i32, FrameSymbol)>, end: i32| {
        if let Some((start, symbol)) = run {
            draw(start, symbol, (end - start) as usize);
        }
    };

    let columns = moving_columns(y, columns);
    let end = columns.end;
    for x in columns {
        let symbol = symbol_at(to, y, x);
        let change = (symbol != symbol_at(from, y, x)).then_some(symbol);
        if run.map(|(_, symbol)| symbol) != change {
            finish(run, x);
            run = change.map(|symbol| (x, symbol));
        }
    }
    finish(run, end);
}

/// The part of `columns` in row `y` where frames can differ at all.
fn moving_columns(y: i32, columns: Range<i32>) -> Range<i32> {
    if !ROWS.contains(&y) {
        return columns.start..columns.start;
    }
    let start = if TAIL_ROWS.contains(&y) {
        columns.start
    } else {
        columns.start.max(COLUMNS.start)
    };
    start..columns.end.min(COLUMNS.end)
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
    fn runs_crops_and_single_cells_agree() {
        const WIDE: Range<i32> = -40..90;

        for frame_index in 0..frame_count() {
            for y in -2..66 {
                let whole = cells(frame_index, y, WIDE);
                let single: Vec<_> = WIDE.map(|x| symbol_at(frame_index, y, x)).collect();
                assert_eq!(whole, single);

                for columns in [-33..-7, -20..0, -3..5, 0..64, 10..11, 60..70, 64..90, 5..5] {
                    let crop =
                        (columns.start - WIDE.start) as usize..(columns.end - WIDE.start) as usize;
                    assert_eq!(cells(frame_index, y, columns), whole[crop]);
                }
            }
        }
    }

    #[test]
    fn applying_the_changes_turns_one_frame_into_the_other() {
        const COLUMNS: Range<i32> = -40..90;

        for from in 0..frame_count() {
            for to in 0..frame_count() {
                for y in -2..66 {
                    let mut row = cells(from, y, COLUMNS);
                    for_each_change(from, to, y, COLUMNS, |start, symbol, count| {
                        let start = (start - COLUMNS.start) as usize;
                        for cell in &mut row[start..start + count] {
                            assert_ne!(*cell, symbol, "an unchanged cell was drawn");
                            *cell = symbol;
                        }
                    });
                    assert_eq!(row, cells(to, y, COLUMNS));
                }
            }
        }
    }
}
