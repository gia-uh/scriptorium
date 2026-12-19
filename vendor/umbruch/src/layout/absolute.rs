//! Constraint solving for absolutely positioned boxes.
//!
//! Implements the equations of CSS 2.1 sections 10.3.7 (width and horizontal margins) and 10.6.4
//! (height and vertical margins) for non-replaced elements in a left-to-right context.
//!
//! All offsets are measured from the padding edge of the containing block; `static_*` is the
//! offset of the margin edge of the box in its static position. `extras` is the sum of padding
//! and border on the respective axis.

use crate::PixelLength as Px;

/// Input of one axis. `None` stands for `auto`.
#[derive(Debug, Copy, Clone, PartialEq)]
pub struct Axis {
    /// Size of the containing block on this axis.
    pub container: Px,
    pub start: Option<Px>,
    pub end: Option<Px>,
    pub size: Option<Px>,
    pub margin_start: Option<Px>,
    pub margin_end: Option<Px>,
    pub extras: Px,
    pub static_start: Px,
}

/// Used values of one axis.
#[derive(Debug, Copy, Clone, PartialEq)]
pub struct AxisResult {
    /// Offset of the margin edge from the start of the containing block.
    pub start: Px,
    /// Content size.
    pub size: Px,
    pub margin_start: Px,
    pub margin_end: Px,
}

/// `fallback_size` is called when the size of the content decides the used size: with the
/// available space on the axis it must return the shrink-to-fit width (horizontal) or the height
/// of the content (vertical).
fn solve(
    axis: Axis,
    negative_free_space_goes_to_start: bool,
    fallback_size: impl FnOnce(Px) -> Px,
) -> AxisResult {
    let Axis {
        container,
        start,
        end,
        size,
        margin_start,
        margin_end,
        extras,
        static_start,
    } = axis;

    // The space that is left when the given values are subtracted from the container.
    let free = |start: Px, size: Px, end: Px, ms: Px, me: Px| {
        container - start - size - end - ms - me - extras
    };

    match (start, size, end) {
        (None, None, None) => {
            let (ms, me) = (
                margin_start.unwrap_or(Px::ZERO),
                margin_end.unwrap_or(Px::ZERO),
            );
            let start = static_start;
            let size = fallback_size(container - start - ms - me - extras);
            AxisResult {
                start,
                size,
                margin_start: ms,
                margin_end: me,
            }
        }
        (Some(start), Some(size), Some(end)) => {
            let (ms, me) = match (margin_start, margin_end) {
                (None, None) => {
                    let free = free(start, size, end, Px::ZERO, Px::ZERO);
                    if free >= Px::ZERO {
                        let start_margin = free / 2;
                        (start_margin, free - start_margin)
                    } else if negative_free_space_goes_to_start {
                        (Px::ZERO, free)
                    } else {
                        (free, Px::ZERO)
                    }
                }
                (None, Some(me)) => (free(start, size, end, Px::ZERO, me), me),
                (Some(ms), None) => (ms, free(start, size, end, ms, Px::ZERO)),
                // over-constrained: `end` is ignored
                (Some(ms), Some(me)) => (ms, me),
            };
            AxisResult {
                start,
                size,
                margin_start: ms,
                margin_end: me,
            }
        }
        _ => {
            let (ms, me) = (
                margin_start.unwrap_or(Px::ZERO),
                margin_end.unwrap_or(Px::ZERO),
            );
            match (start, size, end) {
                (None, None, Some(end)) => {
                    let size = fallback_size(container - end - ms - me - extras);
                    AxisResult {
                        start: free(Px::ZERO, size, end, ms, me),
                        size,
                        margin_start: ms,
                        margin_end: me,
                    }
                }
                (None, Some(size), None) => AxisResult {
                    start: static_start,
                    size,
                    margin_start: ms,
                    margin_end: me,
                },
                (Some(start), None, None) => {
                    let size = fallback_size(container - start - ms - me - extras);
                    AxisResult {
                        start,
                        size,
                        margin_start: ms,
                        margin_end: me,
                    }
                }
                (None, Some(size), Some(end)) => AxisResult {
                    start: free(Px::ZERO, size, end, ms, me),
                    size,
                    margin_start: ms,
                    margin_end: me,
                },
                (Some(start), None, Some(end)) => {
                    let size = free(start, Px::ZERO, end, ms, me).max(Px::ZERO);
                    AxisResult {
                        start,
                        size,
                        margin_start: ms,
                        margin_end: me,
                    }
                }
                (Some(start), Some(size), None) => AxisResult {
                    start,
                    size,
                    margin_start: ms,
                    margin_end: me,
                },
                _ => unreachable!("all-auto and none-auto were handled above"),
            }
        }
    }
}

/// https://www.w3.org/TR/CSS22/visudet.html#abs-non-replaced-width
///
/// `shrink_to_fit` gets the available width and returns the used width.
pub fn solve_horizontal(axis: Axis, shrink_to_fit: impl FnOnce(Px) -> Px) -> AxisResult {
    solve(axis, true, |available| {
        shrink_to_fit(available.max(Px::ZERO))
    })
}

/// https://www.w3.org/TR/CSS22/visudet.html#abs-non-replaced-height
///
/// `content_height` is the height of the laid out content, used when `height` is `auto` and the
/// height is not determined by `top` and `bottom`.
pub fn solve_vertical(axis: Axis, content_height: Px) -> AxisResult {
    solve(axis, false, |_| content_height)
}

/// The shrink-to-fit width: `min(max(preferred minimum width, available width), preferred width)`.
pub fn shrink_to_fit(min_content: Px, max_content: Px, available: Px) -> Px {
    min_content.max(available).min(max_content)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn axis() -> Axis {
        Axis {
            container: Px(200.0),
            start: None,
            end: None,
            size: None,
            margin_start: None,
            margin_end: None,
            extras: Px(0.0),
            static_start: Px(7.0),
        }
    }

    fn horizontal(axis: Axis) -> AxisResult {
        solve_horizontal(axis, |available| {
            shrink_to_fit(Px(30.0), Px(120.0), available)
        })
    }

    #[test]
    fn all_auto_uses_static_position_and_shrink_to_fit() {
        let r = horizontal(axis());
        assert_eq!(
            r,
            AxisResult {
                start: Px(7.0),
                size: Px(120.0),
                margin_start: Px(0.0),
                margin_end: Px(0.0)
            }
        );
        // narrow container: the available width wins over the preferred width
        let r = horizontal(Axis {
            container: Px(100.0),
            ..axis()
        });
        assert_eq!(r.size, Px(93.0));
    }

    #[test]
    fn left_and_right_with_auto_width_fill_the_container() {
        let r = horizontal(Axis {
            start: Some(Px(10.0)),
            end: Some(Px(20.0)),
            extras: Px(6.0),
            ..axis()
        });
        assert_eq!(r.size, Px(164.0));
        assert_eq!(r.start, Px(10.0));
    }

    #[test]
    fn auto_margins_center_the_box() {
        let r = horizontal(Axis {
            start: Some(Px(0.0)),
            end: Some(Px(0.0)),
            size: Some(Px(100.0)),
            ..axis()
        });
        assert_eq!((r.margin_start, r.margin_end), (Px(50.0), Px(50.0)));
    }

    #[test]
    fn negative_free_space_is_given_to_the_end_margin_horizontally() {
        let r = horizontal(Axis {
            start: Some(Px(0.0)),
            end: Some(Px(0.0)),
            size: Some(Px(300.0)),
            ..axis()
        });
        assert_eq!((r.margin_start, r.margin_end), (Px(0.0), Px(-100.0)));
    }

    #[test]
    fn over_constrained_ignores_end() {
        let r = horizontal(Axis {
            start: Some(Px(10.0)),
            end: Some(Px(10.0)),
            size: Some(Px(50.0)),
            margin_start: Some(Px(5.0)),
            margin_end: Some(Px(5.0)),
            ..axis()
        });
        assert_eq!(
            (r.start, r.size, r.margin_start, r.margin_end),
            (Px(10.0), Px(50.0), Px(5.0), Px(5.0))
        );
    }

    #[test]
    fn only_end_set_solves_start() {
        let r = horizontal(Axis {
            end: Some(Px(20.0)),
            size: Some(Px(50.0)),
            ..axis()
        });
        assert_eq!(r.start, Px(130.0));
        // with auto size the width is shrink-to-fit
        let r = horizontal(Axis {
            end: Some(Px(20.0)),
            ..axis()
        });
        assert_eq!((r.size, r.start), (Px(120.0), Px(60.0)));
    }

    #[test]
    fn only_start_and_size_set() {
        let r = horizontal(Axis {
            start: Some(Px(20.0)),
            size: Some(Px(50.0)),
            ..axis()
        });
        assert_eq!((r.start, r.size), (Px(20.0), Px(50.0)));
    }

    #[test]
    fn vertical_auto_height_uses_content_height() {
        let r = solve_vertical(
            Axis {
                start: Some(Px(10.0)),
                ..axis()
            },
            Px(42.0),
        );
        assert_eq!((r.start, r.size), (Px(10.0), Px(42.0)));
        let r = solve_vertical(axis(), Px(42.0));
        assert_eq!((r.start, r.size), (Px(7.0), Px(42.0)));
    }

    #[test]
    fn vertical_top_and_bottom_determine_height() {
        let r = solve_vertical(
            Axis {
                start: Some(Px(10.0)),
                end: Some(Px(30.0)),
                ..axis()
            },
            Px(5.0),
        );
        assert_eq!(r.size, Px(160.0));
    }

    #[test]
    fn vertical_bottom_only_positions_from_the_bottom() {
        let r = solve_vertical(
            Axis {
                end: Some(Px(10.0)),
                ..axis()
            },
            Px(40.0),
        );
        assert_eq!((r.start, r.size), (Px(150.0), Px(40.0)));
    }

    #[test]
    fn vertical_negative_free_space_goes_to_the_start_margin() {
        let r = solve_vertical(
            Axis {
                start: Some(Px(0.0)),
                end: Some(Px(0.0)),
                size: Some(Px(300.0)),
                ..axis()
            },
            Px(0.0),
        );
        assert_eq!((r.margin_start, r.margin_end), (Px(-100.0), Px(0.0)));
    }
}
