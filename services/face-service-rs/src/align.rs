use image::{Rgb, RgbImage};

/// Koordinat referensi standar ArcFace 112x112:
/// [mata_kiri, mata_kanan, ujung_hidung, sudut_mulut_kiri, sudut_mulut_kanan]
pub const ARCFACE_DST_112: [[f32; 2]; 5] = [
    [38.2946, 51.6963],
    [73.5318, 51.5014],
    [56.0252, 71.7366],
    [41.5493, 92.3655],
    [70.7299, 92.2041],
];

/// Menghitung transformasi similarity 2D inverse (dst -> src) tanpa shear
/// mengembalikan [a, b, tx, ty] sehingga:
///   src_x = a * dst_x - b * dst_y + tx
///   src_y = b * dst_x + a * dst_y + ty
pub fn similarity_transform_inv(src: &[[f32; 2]; 5]) -> [f32; 4] {
    let n = 5.0_f32;
    let (mut sx, mut sy, mut dx, mut dy) = (0.0_f32, 0.0_f32, 0.0_f32, 0.0_f32);
    for i in 0..5 {
        sx += src[i][0];
        sy += src[i][1];
        dx += ARCFACE_DST_112[i][0];
        dy += ARCFACE_DST_112[i][1];
    }
    let (msx, msy) = (sx / n, sy / n);
    let (mdx, mdy) = (dx / n, dy / n);

    let (mut num_a, mut num_b, mut den) = (0.0_f32, 0.0_f32, 0.0_f32);
    for i in 0..5 {
        let u = src[i][0] - msx;
        let v = src[i][1] - msy;
        let x = ARCFACE_DST_112[i][0] - mdx;
        let y = ARCFACE_DST_112[i][1] - mdy;
        num_a += x * u + y * v;
        num_b += x * v - y * u;
        den += x * x + y * y;
    }

    let safe_den = den.max(1e-6);
    let a = num_a / safe_den;
    let b = num_b / safe_den;
    let tx = msx - (a * mdx - b * mdy);
    let ty = msy - (b * mdx + a * mdy);
    [a, b, tx, ty]
}

/// Melakukan warp bilinear ke citra 112x112 RGB ter-align untuk input ArcFace 512-D
pub fn align_face_112(img: &RgbImage, landmarks5: &[[f32; 2]; 5]) -> RgbImage {
    let [a, b, tx, ty] = similarity_transform_inv(landmarks5);
    let (w, h) = (img.width() as i32, img.height() as i32);
    let mut out = RgbImage::new(112, 112);
    if w <= 0 || h <= 0 {
        return out;
    }

    for yd in 0..112_u32 {
        for xd in 0..112_u32 {
            let fx = a * (xd as f32) - b * (yd as f32) + tx;
            let fy = b * (xd as f32) + a * (yd as f32) + ty;

            let x0 = fx.floor() as i32;
            let y0 = fy.floor() as i32;
            let dx = fx - (x0 as f32);
            let dy = fy - (y0 as f32);

            let sample = |x: i32, y: i32| -> [f32; 3] {
                let cx = x.clamp(0, w - 1) as u32;
                let cy = y.clamp(0, h - 1) as u32;
                let p = img.get_pixel(cx, cy).0;
                [p[0] as f32, p[1] as f32, p[2] as f32]
            };

            let p00 = sample(x0, y0);
            let p10 = sample(x0 + 1, y0);
            let p01 = sample(x0, y0 + 1);
            let p11 = sample(x0 + 1, y0 + 1);

            let w00 = (1.0 - dx) * (1.0 - dy);
            let w10 = dx * (1.0 - dy);
            let w01 = (1.0 - dx) * dy;
            let w11 = dx * dy;

            let mut rgb = [0u8; 3];
            for c in 0..3 {
                let val = p00[c] * w00 + p10[c] * w10 + p01[c] * w01 + p11[c] * w11;
                rgb[c] = val.round().clamp(0.0, 255.0) as u8;
            }
            out.put_pixel(xd, yd, Rgb(rgb));
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_identity_similarity_transform() {
        let [a, b, tx, ty] = similarity_transform_inv(&ARCFACE_DST_112);
        assert!((a - 1.0).abs() < 1e-4);
        assert!(b.abs() < 1e-4);
        assert!(tx.abs() < 1e-3);
        assert!(ty.abs() < 1e-3);
    }

    #[test]
    fn test_align_face_outputs_112x112() {
        let img = RgbImage::new(320, 240);
        let lm = [
            [120.0, 90.0],
            [180.0, 90.0],
            [150.0, 125.0],
            [125.0, 160.0],
            [175.0, 160.0],
        ];
        let aligned = align_face_112(&img, &lm);
        assert_eq!(aligned.dimensions(), (112, 112));
    }
}
