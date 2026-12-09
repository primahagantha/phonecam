//! Gate 0 vision & effects CPU micro-benchmark.
//!
//! Run: `cargo run --release -p phonecam-media --example vision_bench`

use std::time::Instant;

use phonecam_media::{
    apply_lut_preset_with_strength, apply_portrait_bokeh_with_matte, AutoFramingTracker,
    EffectsScratch, FaceDetector, GestureDetector, GestureMode, LutPreset,
};

fn bench_percentile(name: &str, iters: usize, mut f: impl FnMut()) {
    for _ in 0..10 {
        f();
    }
    let mut samples_us = Vec::with_capacity(iters);
    for _ in 0..iters {
        let t0 = Instant::now();
        f();
        samples_us.push(t0.elapsed().as_secs_f64() * 1000.0);
    }
    samples_us.sort_by(|a, b| a.partial_cmp(b).unwrap_or(std::cmp::Ordering::Equal));
    let p50 = samples_us[iters / 2];
    let p95 = samples_us[(iters * 95) / 100];
    println!("{name:<38} p50={p50:>6.3} ms  p95={p95:>6.3} ms");
}

fn synthetic_scene(w: usize, h: usize) -> Vec<u8> {
    let mut bgra = vec![0u8; w * h * 4];
    for y in 0..h {
        for x in 0..w {
            let idx = (y * w + x) * 4;
            let in_face = ((x as isize - (w as isize / 2)).pow(2)
                + (y as isize - (h as isize / 3)).pow(2))
                < ((h / 5) as isize).pow(2);
            if in_face {
                bgra[idx] = 120;
                bgra[idx + 1] = 150;
                bgra[idx + 2] = 210;
            } else {
                bgra[idx] = 70;
                bgra[idx + 1] = 85;
                bgra[idx + 2] = 100;
            }
            bgra[idx + 3] = 255;
        }
    }
    bgra
}

fn main() {
    let frame_1080 = synthetic_scene(1920, 1080);
    let mut fx_1080 = frame_1080.clone();
    let frame_vision = synthetic_scene(320, 180);
    let matte = vec![192u8; 256 * 144];

    let mut face_det = FaceDetector::new();
    let mut gest_det = GestureDetector::with_mode(GestureMode::CoreThree);
    let mut scratch = EffectsScratch::default();
    let mut tracker = AutoFramingTracker::default();
    let mut crop_dst = vec![0u8; 1920 * 1080 * 4];

    println!("--- PhoneCam Vision & Effects CPU Benchmark (single-threaded) ---");
    bench_percentile("FaceDetector 320x180", 200, || {
        let r = face_det.detect(&frame_vision, 320, 180);
        std::hint::black_box(r);
    });
    bench_percentile("GestureDetector CoreThree 320x180", 200, || {
        let ev = gest_det.detect_with_dt(&frame_vision, 320, 180, None, 33);
        std::hint::black_box(ev);
    });
    bench_percentile("PortraitBokeh+Matte 1080p", 50, || {
        apply_portrait_bokeh_with_matte(
            &mut fx_1080,
            1920,
            1080,
            &matte,
            256,
            144,
            0.7,
            &mut scratch,
        );
    });
    bench_percentile("LUT WarmStudio 1080p (1.0)", 50, || {
        apply_lut_preset_with_strength(&mut fx_1080, LutPreset::WarmStudio, 1.0);
    });
    bench_percentile("AutoFraming crop 1080p (1.5x)", 50, || {
        tracker.set_zoom(1.5);
        tracker.step_with_dt(None, 0.016);
        let crop = tracker.compute_crop_f32(1920, 1080);
        AutoFramingTracker::crop_bgra_with_scratch(
            &frame_1080,
            1920,
            1080,
            crop,
            &mut crop_dst,
            1920,
            1080,
            &mut scratch,
        );
    });
}
