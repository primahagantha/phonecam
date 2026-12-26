//! Two inward L poses around a single visible face. Normalized span changes
//! are relative to palm size so leaning closer is not a zoom command.
use crate::{face_detect::FaceRect, gesture::HandKeypoints};
use std::time::{Duration, Instant};

#[derive(Clone, Copy)]
struct Pose {
    span: f32,
    centers: [[f32; 2]; 2],
    sides: [f32; 2],
    face: FaceRect,
}

fn palm(h: &HandKeypoints, sign: f32) -> Option<f32> {
    let p = &h.lm_img_norm;
    if !(0.85..=1.).contains(&h.confidence)
        || !(0.25..=4.).contains(&h.img_aspect)
        || !p.iter().flatten().all(|v| (0.0..=1.).contains(v))
    {
        return None;
    }
    let offset = |i: usize, j: usize| ((p[i][0] - p[j][0]) * h.img_aspect, p[i][1] - p[j][1]);
    let len = |i, j| {
        let (x, y) = offset(i, j);
        x.hypot(y)
    };
    let size = len(0, 9);
    let (x, y) = offset(8, 5);
    let (u, v) = offset(4, 2);
    if !(0.035..=0.38).contains(&size)
        || -y < 0.7 * size
        || x.abs() > 0.45 * (-y)
        || u * sign < 0.38 * size
        || v.abs() > 0.55 * u.abs()
        || (x * u + y * v).abs() > 0.42 * len(8, 5) * len(4, 2)
        || [12, 16, 20]
            .iter()
            .any(|&tip| len(tip, tip - 3) > 0.65 * size || p[tip][1] < p[tip - 2][1])
    {
        return None;
    }
    Some(size)
}

fn pose(hands: &[HandKeypoints], face: FaceRect) -> Option<Pose> {
    let [a, b] = hands else {
        return None;
    };
    let (l, r) = if a.lm_img_norm[9][0] < b.lm_img_norm[9][0] {
        (a, b)
    } else {
        (b, a)
    };
    let (left, right) = (l.lm_img_norm[9], r.lm_img_norm[9]);
    let (ls, rs) = (palm(l, 1.)?, palm(r, -1.)?);
    let span = (right[0] - left[0]) * l.img_aspect;
    if !(0.8..=1.).contains(&face.confidence)
        || !(0.04..=0.65).contains(&face.width)
        || !(0.0..=1.).contains(&face.center_x)
        || !(0.0..=1.).contains(&face.center_y)
        || !(0.5..=1.).contains(&(l.handedness - r.handedness).abs())
        || !(0.65..=1.55).contains(&(ls / rs))
        || (left[1] - right[1]).abs() > 0.15
        || (face.center_y - (left[1] + right[1]) * 0.5).abs() > 0.30
        || left[0] >= face.center_x - face.width * 0.5
        || right[0] <= face.center_x + face.width * 0.5
        || !(2.0..=12.0).contains(&(span / ((ls + rs) * 0.5)))
    {
        return None;
    }
    Some(Pose {
        span: span / ((ls + rs) * 0.5),
        centers: [left, right],
        sides: [l.handedness, r.handedness],
        face,
    })
}

#[derive(Default)]
pub(crate) struct Brackets {
    tracking: Option<(Pose, Instant, Instant, f32)>,
    release: Option<Instant>,
    clear_since: Option<Instant>,
}

#[derive(Default, Debug, Clone, Copy)]
pub(crate) struct Motion {
    pub suppress: bool,
    pub delta: Option<f32>,
    pub progress: f32,
}

impl Brackets {
    pub fn observe(
        &mut self,
        now: Instant,
        hands: &[HandKeypoints],
        face: Option<FaceRect>,
    ) -> Motion {
        let blocked = Motion {
            suppress: true,
            ..Default::default()
        };
        if let Some(end) = self.release {
            if hands.is_empty() {
                let start = *self.clear_since.get_or_insert(now);
                if now.saturating_duration_since(start) >= Duration::from_millis(180)
                    && now.saturating_duration_since(end) >= Duration::from_millis(1500)
                {
                    *self = Self::default();
                }
            } else {
                self.clear_since = None;
            }
            return blocked;
        }
        let current = face.and_then(|f| pose(hands, f));
        let Some((previous, start, last, reference)) = self.tracking else {
            if let Some(p) = current {
                self.tracking = Some((p, now, now, p.span));
                return blocked;
            }
            // Reserve a leading L so a late second hand cannot cause an Index command.
            if hands
                .iter()
                .any(|h| palm(h, 1.).is_some() || palm(h, -1.).is_some())
            {
                return blocked;
            }
            return Motion::default();
        };
        let dt = now.saturating_duration_since(last);
        let stable = current.filter(|p| {
            let d = |a: [f32; 2], b: [f32; 2]| (a[0] - b[0]).hypot(a[1] - b[1]);
            dt <= Duration::from_millis(250)
                && !dt.is_zero()
                && (p.sides[0] - previous.sides[0]).abs() < 0.5
                && (p.sides[1] - previous.sides[1]).abs() < 0.5
                && d(p.centers[0], previous.centers[0]) < 0.12
                && d(p.centers[1], previous.centers[1]) < 0.12
                && (p.face.center_x - previous.face.center_x)
                    .hypot(p.face.center_y - previous.face.center_y)
                    < 0.1
        });
        let Some(p) = stable else {
            self.tracking = None;
            self.release = Some(now);
            return blocked;
        };
        let age = now.saturating_duration_since(start).as_secs_f32();
        if age < 0.5 || last.saturating_duration_since(start) < Duration::from_millis(500) {
            self.tracking = Some((p, start, now, p.span));
            return Motion {
                progress: (age * 2.).min(1.),
                ..blocked
            };
        }
        let change = p.span / reference - 1.;
        let limit = 0.6 * dt.as_secs_f32();
        let delta = if change.abs() <= 0.05 {
            0.
        } else {
            change.clamp(-limit, limit)
        };
        self.tracking = Some((p, start, now, reference * (1. + delta)));
        Motion {
            delta: Some(delta),
            progress: 1.,
            ..blocked
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn pair(half_span: f32) -> [HandKeypoints; 2] {
        [1., -1.].map(|sign| {
            let x = 0.5 - sign * half_span;
            let mut p = [[x, 0.5]; 21];
            p[0] = [x, 0.61];
            p[8] = [x, 0.36];
            p[4] = [x + 0.08 * sign, 0.50];
            HandKeypoints {
                lm_img_norm: p,
                lm_crop: [[0.; 3]; 21],
                lm_world: [[0.; 3]; 21],
                img_aspect: 1.,
                confidence: 0.95,
                handedness: (sign + 1.) / 2.,
            }
        })
    }

    #[test]
    fn two_ls_debounce_rate_limit_and_require_release() {
        let start = Instant::now();
        let face = Some(FaceRect::new(0.4, 0.3, 0.2, 0.25, 0.92));
        for trial in 0..100 {
            let dt = [16, 33, 66][trial % 3];
            let delay = [0, 100, 300, 600][trial % 4];
            let mut tracker = Brackets::default();
            let mut ms = 0;
            while ms < delay {
                let leading =
                    tracker.observe(start + Duration::from_millis(ms), &pair(0.2)[..1], face);
                assert!(leading.suppress && leading.delta.is_none());
                ms += dt;
            }
            let begin = ms;
            while ms - begin < 700 {
                let mut hands = pair(if ms % 2 == 0 { 0.20 } else { 0.204 });
                if trial % 2 == 0 {
                    hands.swap(0, 1);
                }
                let r = tracker.observe(start + Duration::from_millis(ms), &hands, face);
                assert!(r.suppress && r.delta.unwrap_or_default() == 0.);
                if ms - begin < 500 {
                    assert!(r.delta.is_none());
                }
                ms += dt;
            }
            let sign = if trial % 2 == 0 { 1. } else { -1. };
            let step = tracker
                .observe(
                    start + Duration::from_millis(ms),
                    &pair(0.2 + sign * 0.05),
                    face,
                )
                .delta
                .unwrap();
            assert!(step * sign > 0. && step.abs() <= 0.6 * dt as f32 / 1000. + 1e-6);
            ms += dt;
            let lost = tracker.observe(start + Duration::from_millis(ms), &pair(0.2)[..1], face);
            assert!(lost.suppress && lost.delta.is_none());
            for elapsed in [100, 500, 1650] {
                let held = tracker.observe(
                    start + Duration::from_millis(ms + elapsed),
                    &pair(0.2),
                    face,
                );
                assert!(held.suppress && held.delta.is_none());
            }
            for elapsed in [1700, 1900] {
                tracker.observe(start + Duration::from_millis(ms + elapsed), &[], face);
            }
            assert!(
                !tracker
                    .observe(start + Duration::from_millis(ms + 2000), &[], face)
                    .suppress
            );
        }
    }

    #[test]
    fn rejects_bad_landmarks_and_stale_or_missing_subject() {
        let mut hands = pair(0.20);
        let face = FaceRect::new(0.4, 0.3, 0.2, 0.25, 0.92);
        let mut b = Brackets::default();
        let t = Instant::now();
        assert!(b.observe(t, &hands, None).suppress);
        assert!(b.tracking.is_none());
        assert!(b.observe(t, &hands, Some(face)).suppress);
        let late = b.observe(t + Duration::from_millis(550), &hands, Some(face));
        assert!(late.suppress && late.delta.is_none() && b.tracking.is_none());
        let mut swapped = hands;
        swapped[0].handedness = 0.;
        swapped[1].handedness = 1.;
        let mut replacement = Brackets::default();
        replacement.observe(t, &hands, Some(face));
        replacement.observe(t + Duration::from_millis(50), &swapped, Some(face));
        assert!(replacement.tracking.is_none());
        hands[0].lm_img_norm[12][1] = 0.35;
        assert!(pose(&hands, face).is_none());
        hands[0].lm_img_norm[12][1] = f32::NAN;
        assert!(pose(&hands, face).is_none());
    }
}
