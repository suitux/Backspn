//! The sample formats the output can be written in. The engine renders
//! 32-bit float; a device that only takes integers gets them converted.

use cpal::{I24, SampleFormat, SizedSample};

/// The formats the output can be written in, best first.
const FORMATS: [SampleFormat; 4] = [
    SampleFormat::F32,
    SampleFormat::I32,
    SampleFormat::I24,
    SampleFormat::I16,
];

pub fn writable(format: SampleFormat) -> bool {
    FORMATS.contains(&format)
}

/// The best format to write among those a device offers.
pub fn best(offered: &[SampleFormat]) -> Option<SampleFormat> {
    FORMATS.into_iter().find(|f| offered.contains(f))
}

/// An integer sample the rendered float output converts to. Levels beyond
/// full scale clip.
pub trait IntSample: SizedSample + Send + 'static {
    fn from_f32(sample: f32) -> Self;
}

fn scaled(sample: f32, full_scale: f64) -> i32 {
    (f64::from(sample.clamp(-1.0, 1.0)) * full_scale).round() as i32
}

impl IntSample for i16 {
    fn from_f32(sample: f32) -> Self {
        scaled(sample, f64::from(i16::MAX)) as i16
    }
}

impl IntSample for I24 {
    fn from_f32(sample: f32) -> Self {
        I24::new_unchecked(scaled(sample, 8_388_607.0))
    }
}

impl IntSample for i32 {
    fn from_f32(sample: f32) -> Self {
        scaled(sample, f64::from(i32::MAX))
    }
}

pub fn convert<T: IntSample>(rendered: &[f32], out: &mut [T]) {
    for (o, s) in out.iter_mut().zip(rendered) {
        *o = T::from_f32(*s);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn float_is_preferred_then_the_deepest_integer() {
        use SampleFormat::{F32, I16, I24, I32, U8};
        assert_eq!(best(&[I16, F32, I32]), Some(F32));
        assert_eq!(best(&[I16, I24, I32]), Some(I32));
        assert_eq!(best(&[I16, I24]), Some(I24));
        assert_eq!(best(&[U8, I16]), Some(I16));
        assert_eq!(best(&[U8]), None);
        assert_eq!(best(&[]), None);
        assert!(writable(I24));
        assert!(!writable(U8));
    }

    #[test]
    fn full_scale_maps_to_the_integer_range_and_clips_beyond() {
        assert_eq!(i16::from_f32(0.0), 0);
        assert_eq!(i16::from_f32(1.0), i16::MAX);
        assert_eq!(i16::from_f32(-1.0), -i16::MAX);
        assert_eq!(i16::from_f32(3.0), i16::MAX);
        assert_eq!(i16::from_f32(-3.0), -i16::MAX);
        assert_eq!(i16::from_f32(0.5), 16_384);
        assert_eq!(I24::from_f32(1.5).inner(), 8_388_607);
        assert_eq!(I24::from_f32(-1.0).inner(), -8_388_607);
        assert_eq!(I24::from_f32(0.0).inner(), 0);
        assert_eq!(i32::from_f32(1.0), i32::MAX);
        assert_eq!(i32::from_f32(-2.0), -i32::MAX);
        assert_eq!(i32::from_f32(0.0), 0);
    }

    #[test]
    fn a_block_converts_sample_by_sample() {
        let mut out = [7i16; 3];
        convert(&[0.0, 1.0, -1.0], &mut out);
        assert_eq!(out, [0, i16::MAX, -i16::MAX]);
    }
}
