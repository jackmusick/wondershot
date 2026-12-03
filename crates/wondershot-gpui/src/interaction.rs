//! Shared pointer geometry for native painting, hit testing, and acceptance tests.
use crate::document::{Point, Rect, SelectionControls, SelectionEdit};

pub const HANDLE_RADIUS: f64 = 8.;
pub const ROTATION_OFFSET: f64 = 24.;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Handle {
    Corner(usize),
    Rotation,
    Endpoint(usize),
}

pub fn corners([x, y, w, h]: Rect) -> [Point; 4] {
    [[x, y], [x + w, y], [x, y + h], [x + w, y + h]]
}

pub fn handles(controls: SelectionControls, scale: f64) -> Vec<(Handle, Point)> {
    match controls {
        SelectionControls::Box(bounds) => {
            let mut result: Vec<_> = corners(bounds)
                .into_iter()
                .enumerate()
                .map(|(i, p)| (Handle::Corner(i), p))
                .collect();
            result.push((
                Handle::Rotation,
                [
                    bounds[0] + bounds[2] / 2.,
                    bounds[1] - ROTATION_OFFSET / scale.max(0.001),
                ],
            ));
            result
        }
        SelectionControls::Endpoints(points) => points
            .into_iter()
            .enumerate()
            .map(|(i, p)| (Handle::Endpoint(i), p))
            .collect(),
        SelectionControls::Quad { corners, .. } => {
            let mut result: Vec<_> = corners
                .into_iter()
                .enumerate()
                .map(|(i, p)| (Handle::Corner(i), p))
                .collect();
            let edge = [corners[1][0] - corners[0][0], corners[1][1] - corners[0][1]];
            let length = (edge[0] * edge[0] + edge[1] * edge[1]).sqrt().max(1e-9);
            let offset = ROTATION_OFFSET / scale.max(0.001);
            result.push((
                Handle::Rotation,
                [
                    (corners[0][0] + corners[1][0]) / 2. + edge[1] / length * offset,
                    (corners[0][1] + corners[1][1]) / 2. - edge[0] / length * offset,
                ],
            ));
            result
        }
        SelectionControls::MoveOnly(_) => Vec::new(),
    }
}

pub fn hit_handle(controls: SelectionControls, point: Point, scale: f64) -> Option<Handle> {
    handles(controls, scale)
        .into_iter()
        .find_map(|(handle, p)| {
            ((p[0] - point[0]).abs() * scale <= HANDLE_RADIUS
                && (p[1] - point[1]).abs() * scale <= HANDLE_RADIUS)
                .then_some(handle)
        })
}

#[derive(Clone, Copy, Debug)]
pub struct SelectionGesture {
    pub handle: Option<Handle>,
    pub start: Point,
    pub bounds: Rect,
    pub rotation: f64,
    pub controls: Option<SelectionControls>,
}

impl SelectionGesture {
    pub fn edit(self, point: Point, snap: bool) -> SelectionEdit {
        match self.handle {
            Some(Handle::Corner(index)) => {
                if let Some(SelectionControls::Quad { corners, uniform }) = self.controls {
                    let anchor = corners[3 - index];
                    let current = corners[index];
                    let point = [
                        current[0] + point[0] - self.start[0],
                        current[1] + point[1] - self.start[1],
                    ];
                    let x = [corners[1][0] - corners[0][0], corners[1][1] - corners[0][1]];
                    let y = [corners[2][0] - corners[0][0], corners[2][1] - corners[0][1]];
                    let w = (x[0] * x[0] + x[1] * x[1]).sqrt().max(1.);
                    let h = (y[0] * y[0] + y[1] * y[1]).sqrt().max(1.);
                    let delta = [point[0] - anchor[0], point[1] - anchor[1]];
                    let mut size = [
                        ((delta[0] * x[0] + delta[1] * x[1]) / w
                            * if index % 2 == 0 { -1. } else { 1. })
                        .max(1.),
                        ((delta[0] * y[0] + delta[1] * y[1]) / h
                            * if index < 2 { -1. } else { 1. })
                        .max(1.),
                    ];
                    if uniform {
                        let factor =
                            ((size[0] * w + size[1] * h) / (w * w + h * h)).max(1. / w.min(h));
                        size = [w * factor, h * factor];
                    }
                    return SelectionEdit::ResizeLocal {
                        size,
                        anchor,
                        corner: index,
                    };
                }
                let current = corners(self.bounds)[index];
                let point = [
                    current[0] + point[0] - self.start[0],
                    current[1] + point[1] - self.start[1],
                ];
                let anchor = corners(self.bounds)[3 - index];
                SelectionEdit::Resize([
                    anchor[0].min(point[0]),
                    anchor[1].min(point[1]),
                    (point[0] - anchor[0]).abs().max(1.),
                    (point[1] - anchor[1]).abs().max(1.),
                ])
            }
            Some(Handle::Rotation) => {
                let center = [
                    self.bounds[0] + self.bounds[2] / 2.,
                    self.bounds[1] + self.bounds[3] / 2.,
                ];
                let angle = |p: Point| (p[1] - center[1]).atan2(p[0] - center[0]).to_degrees();
                let mut degrees = self.rotation + angle(point) - angle(self.start);
                if snap {
                    degrees = (degrees / 15.).round() * 15.;
                }
                SelectionEdit::Rotate(degrees)
            }
            Some(Handle::Endpoint(index)) => SelectionEdit::Endpoint(index, point),
            None => SelectionEdit::Move([point[0] - self.start[0], point[1] - self.start[1]]),
        }
    }
}

pub fn cut_preview(rect: Rect, horizontal: bool, dims: (u32, u32)) -> Rect {
    if horizontal {
        [0., rect[1], f64::from(dims.0), rect[3]]
    } else {
        [rect[0], 0., rect[2], f64::from(dims.1)]
    }
}

pub fn arrow_head(start: Point, end: Point, width: f64) -> [Point; 2] {
    let angle = (end[1] - start[1]).atan2(end[0] - start[0]);
    let size = (width * 3.).max(8.);
    [
        [
            end[0] - size * (angle - 0.48).cos(),
            end[1] - size * (angle - 0.48).sin(),
        ],
        [
            end[0] - size * (angle + 0.48).cos(),
            end[1] - size * (angle + 0.48).sin(),
        ],
    ]
}

pub fn ellipse_points([x, y, w, h]: Rect) -> Vec<Point> {
    (0..=96)
        .map(|i| {
            let t = i as f64 * std::f64::consts::TAU / 96.;
            [x + w / 2. + w / 2. * t.cos(), y + h / 2. + h / 2. * t.sin()]
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn every_painted_handle_has_a_constant_screen_size_hit_target() {
        for scale in [0.05, 0.2, 1., 4., 12.] {
            for controls in [
                SelectionControls::Box([100., 100., 5000., 4000.]),
                SelectionControls::Endpoints([[100., 100.], [5100., 4100.]]),
            ] {
                for (handle, point) in handles(controls, scale) {
                    assert_eq!(hit_handle(controls, point, scale), Some(handle));
                    assert_eq!(
                        hit_handle(controls, [point[0] + 7. / scale, point[1]], scale),
                        Some(handle)
                    );
                    assert_eq!(
                        hit_handle(controls, [point[0] + 9. / scale, point[1]], scale),
                        None
                    );
                }
            }
        }
        assert!(handles(SelectionControls::MoveOnly([0., 0., 100., 100.]), 1.).is_empty());
    }
    #[test]
    fn all_four_corners_keep_opposite_corner_fixed_and_can_cross_it() {
        let bounds = [50., 60., 100., 80.];
        for index in 0..4 {
            let gesture = SelectionGesture {
                handle: Some(Handle::Corner(index)),
                start: corners(bounds)[index],
                bounds,
                rotation: 0.,
                controls: None,
            };
            let anchor = corners(bounds)[3 - index];
            for point in [[20., 30.], [200., 180.]] {
                let SelectionEdit::Resize(rect) = gesture.edit(point, false) else {
                    panic!()
                };
                assert!(corners(rect).contains(&anchor));
                assert!(corners(rect).contains(&point));
            }
        }
    }
    #[test]
    fn rotation_is_relative_to_drag_start_and_shift_snaps_to_fifteen_degrees() {
        let gesture = SelectionGesture {
            handle: Some(Handle::Rotation),
            start: [100., 20.],
            bounds: [50., 60., 100., 80.],
            rotation: 30.,
            controls: None,
        };
        assert_eq!(
            gesture.edit([180., 100.], false),
            SelectionEdit::Rotate(120.)
        );
        let SelectionEdit::Rotate(value) = gesture.edit([180., 102.], true) else {
            panic!()
        };
        assert_eq!(value, 120.);
    }
    #[test]
    fn endpoint_gestures_reaim_one_end_and_cut_preview_matches_removed_band() {
        for index in 0..2 {
            let gesture = SelectionGesture {
                handle: Some(Handle::Endpoint(index)),
                start: [10., 10.],
                bounds: [0., 0., 100., 100.],
                rotation: 0.,
                controls: None,
            };
            assert_eq!(
                gesture.edit([40., 70.], false),
                SelectionEdit::Endpoint(index, [40., 70.])
            );
        }
        assert_eq!(
            cut_preview([20., 30., 40., 50.], false, (800, 600)),
            [20., 0., 40., 600.]
        );
        assert_eq!(
            cut_preview([20., 30., 40., 50.], true, (800, 600)),
            [0., 30., 800., 50.]
        );
    }
}
