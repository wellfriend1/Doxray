//! Installed AVIF loader color-state routing. Preserve operation insertion
//! order, strict cost replacement and swap-removal: equal-cost alpha/profile
//! paths can otherwise select different source arithmetic.
use crate::{Failure, Result, avif::Frame};

#[derive(Clone, Copy)]
pub(super) struct Signal {
    pub(super) matrix: u32,
    pub(super) primaries: u32,
    pub(super) transfer: u32,
    pub(super) full: bool,
}
impl Signal {
    fn raw(frame: &Frame) -> Self {
        Self {
            matrix: frame.matrix,
            primaries: frame.primaries,
            transfer: frame.transfer,
            full: frame.full,
        }
    }
    fn undefined() -> Self {
        Self {
            matrix: 2,
            primaries: 2,
            transfer: 2,
            full: true,
        }
    }
    fn resolved(mut self) -> Self {
        if self.matrix == 2 {
            self.matrix = 6;
        }
        if self.primaries == 2 {
            self.primaries = 1;
        }
        if self.transfer == 2 {
            self.transfer = 13;
        }
        self
    }
}
pub(super) fn resolve_frame_signal(frame: &mut Frame) {
    let signal = Signal::raw(frame).resolved();
    frame.matrix = signal.matrix;
    frame.primaries = signal.primaries;
    frame.transfer = signal.transfer;
    frame.full = signal.full;
}

#[derive(Clone, Copy, PartialEq)]
enum Surface {
    Mono,
    Yuv(u32),
    Rgb,
    Packed8,
    Packed16(bool),
    YuvPacked8,
    YuvPacked16(bool),
}
#[derive(Clone, Copy)]
struct State {
    surface: Surface,
    depth: u8,
    alpha: Option<u8>,
    signal: Signal,
}
impl State {
    fn same(self, other: Self) -> bool {
        self.surface == other.surface
            && self.depth == other.depth
            && self.alpha == other.alpha
            && (!matches!(
                self.surface,
                Surface::Yuv(_) | Surface::YuvPacked8 | Surface::YuvPacked16(_)
            ) || self.signal.matrix == other.signal.matrix
                && self.signal.primaries == other.signal.primaries
                && self.signal.full == other.signal.full)
    }
    fn aligned(self) -> bool {
        self.alpha.is_none_or(|depth| depth == self.depth)
    }
    fn output(self, surface: Surface, alpha: Option<u8>) -> Self {
        Self {
            surface,
            alpha,
            signal: Signal::undefined(),
            ..self
        }
    }
}
#[derive(Clone, Copy)]
pub(super) enum ColorKind {
    Generic,
    Fixed420,
    High420,
    Mono,
}
#[derive(Clone, Copy)]
enum Operation {
    Color(ColorKind),
    Pack,
    Mono420,
    AdjustAlpha,
    Upsample,
}
#[derive(Clone, Copy)]
struct Node {
    state: State,
    cost: u32,
    previous: Option<usize>,
    operation: Option<Operation>,
}

// Only operations applicable to the native decoder's mono/YUV 8/10/12-bit
// inputs and this loader's RGB/RGBA, same-depth output appear here. Bayer,
// target-YCbCr downsampling and different-depth destinations are distinct
// original modes; they are not silently admitted by this raster receiver.
fn edges(input: State, target: State) -> Vec<(State, Operation, u32)> {
    let mut result = Vec::new();
    let mut push = |state, operation, cost| result.push((state, operation, cost));
    // Original operation pool: RGB8 packing; RGB8 unpacking; generic HDR,
    // generic SDR; direct420 RGB24, RGBA32, HDR LE/BE; HDR/SDR16 packing;
    // mono-to420, mono8 direct; endian swap; HDR unpack; alpha; bilinear.
    if input.surface == Surface::Rgb && input.depth == 8 && input.aligned() {
        push(input.output(Surface::Packed8, Some(8)), Operation::Pack, 11);
        push(input.output(Surface::Packed8, None), Operation::Pack, 11);
    }
    if input.surface == Surface::Packed8 && input.depth == 8 {
        push(
            input.output(Surface::Rgb, target.alpha),
            Operation::Pack,
            11,
        );
    }
    if matches!(input.surface, Surface::Yuv(1..=3)) && !matches!(input.signal.matrix, 11 | 14) {
        push(
            input.output(Surface::Rgb, input.alpha),
            Operation::Color(ColorKind::Generic),
            11,
        );
    }
    let direct =
        input.surface == Surface::Yuv(1) && !matches!(input.signal.matrix, 0 | 8 | 11 | 14);
    if direct && input.depth == 8 && input.signal.full && input.alpha.is_none() {
        push(
            input.output(Surface::Packed8, None),
            Operation::Color(ColorKind::Fixed420),
            11,
        );
    }
    if direct && input.depth == 8 && input.signal.full && input.aligned() {
        push(
            input.output(Surface::Packed8, Some(8)),
            Operation::Color(ColorKind::Fixed420),
            11,
        );
    }
    if direct && input.depth > 8 && input.aligned() {
        push(
            input.output(Surface::Packed16(false), input.alpha),
            Operation::Color(ColorKind::High420),
            11,
        );
        push(
            input.output(Surface::Packed16(true), input.alpha),
            Operation::Color(ColorKind::High420),
            11,
        );
    }
    if input.surface == Surface::Rgb && input.aligned() {
        if input.alpha.is_none() {
            push(
                input.output(Surface::Packed16(true), None),
                Operation::Pack,
                11,
            );
        }
        push(
            input.output(Surface::Packed16(true), Some(input.depth)),
            Operation::Pack,
            11,
        );
    }
    if input.surface == Surface::Mono {
        push(
            input.output(Surface::Yuv(1), input.alpha),
            Operation::Mono420,
            6,
        );
        if input.depth == 8 && input.aligned() {
            if input.alpha.is_none() {
                push(
                    input.output(Surface::Packed8, None),
                    Operation::Color(ColorKind::Mono),
                    11,
                );
            }
            push(
                input.output(Surface::Packed8, Some(8)),
                Operation::Color(ColorKind::Mono),
                11,
            );
        }
    }
    if let Surface::Packed16(big_endian) = input.surface {
        push(
            input.output(Surface::Packed16(!big_endian), input.alpha),
            Operation::Pack,
            11,
        );
        if input.depth > 8 {
            push(
                input.output(Surface::Rgb, target.alpha),
                Operation::Pack,
                11,
            );
        }
    }
    // The original generic RGB-to-YCbCr operation emits the target chroma
    // even for an interleaved RGB destination. These dead-end YCbCr states
    // still occupy the border and affect its swap-removal/tie ordering.
    if input.surface == Surface::Rgb && input.aligned() && !matches!(target.signal.matrix, 11 | 14)
    {
        let surface = if target.surface == Surface::Packed8 {
            Surface::YuvPacked8
        } else {
            Surface::YuvPacked16(matches!(target.surface, Surface::Packed16(true)))
        };
        push(
            State {
                surface,
                signal: target.signal,
                ..input
            },
            Operation::Pack,
            11,
        );
    }
    if matches!(
        input.surface,
        Surface::Mono | Surface::Yuv(_) | Surface::Rgb
    ) && !input.aligned()
    {
        push(
            State {
                alpha: Some(input.depth),
                ..input
            },
            Operation::AdjustAlpha,
            11,
        );
    }
    if matches!(input.surface, Surface::Yuv(1 | 2)) && input.signal.matrix != 0 {
        push(
            State {
                surface: Surface::Yuv(3),
                ..input
            },
            Operation::Upsample,
            11,
        );
    }
    result
}

pub(super) struct Route {
    pub(super) kind: ColorKind,
    pub(super) signal: Signal,
    pub(super) upsample: bool,
}
pub(super) fn plan(frame: &Frame) -> Result<Route> {
    if !matches!(frame.depth, 8 | 10 | 12)
        || frame
            .alpha_depth
            .is_some_and(|depth| !matches!(depth, 8 | 10 | 12))
        || frame.layout > 3
    {
        return Err(Failure("INVALID_IMAGE"));
    }
    let input = State {
        surface: if frame.layout == 0 {
            Surface::Mono
        } else {
            Surface::Yuv(frame.layout)
        },
        depth: frame.depth,
        alpha: frame.alpha_depth,
        signal: Signal::raw(frame).resolved(),
    };
    let target = State {
        surface: if frame.depth == 8 {
            Surface::Packed8
        } else {
            Surface::Packed16(true)
        },
        alpha: frame.alpha_depth.map(|_| frame.depth),
        signal: Signal {
            matrix: 6,
            primaries: 1,
            transfer: 13,
            full: true,
        },
        ..input
    };
    let mut border = vec![Node {
        state: input,
        cost: 0,
        previous: None,
        operation: None,
    }];
    let mut processed: Vec<Node> = Vec::new();
    while !border.is_empty() {
        if processed.len() + border.len() > 256 {
            return Err(Failure("IMAGE_TOO_LARGE"));
        }
        let mut minimum = 0;
        for index in 1..border.len() {
            if border[index].cost < border[minimum].cost {
                minimum = index;
            }
        }
        let node = border.swap_remove(minimum);
        let current = processed.len();
        processed.push(node);
        if node.state.same(target) {
            let mut path = Vec::new();
            let mut cursor = current;
            while let Some(previous) = processed[cursor].previous {
                path.push(processed[cursor]);
                cursor = previous;
            }
            path.reverse();
            let mut signal = Signal::raw(frame);
            let mut upsample = false;
            for step in path {
                match step.operation.ok_or(Failure("INVALID_IMAGE"))? {
                    Operation::Color(kind) => {
                        return Ok(Route {
                            kind,
                            signal,
                            upsample,
                        });
                    }
                    Operation::Upsample => {
                        upsample = true;
                        signal = step.state.signal;
                    }
                    _ => signal = step.state.signal,
                }
            }
            return Err(Failure("NATIVE_AVIF_COLOR_PENDING"));
        }
        for (state, operation, cost) in edges(node.state, target) {
            if processed.iter().any(|seen| seen.state.same(state)) {
                continue;
            }
            let cost = node.cost + cost;
            let next = Node {
                state,
                cost,
                previous: Some(current),
                operation: Some(operation),
            };
            if let Some(existing) = border.iter_mut().find(|seen| seen.state.same(state)) {
                if existing.cost > cost {
                    *existing = next;
                }
            } else {
                border.push(next);
            }
        }
    }
    Err(Failure("NATIVE_AVIF_COLOR_PENDING"))
}
