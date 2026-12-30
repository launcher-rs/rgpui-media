//! 色彩语义映射与 CPU 转色：从容器元数据到主仓 [`YuvColorSpace`]，以及
//! Yuv420p → RGBA 的 CPU 转换（Linux 同设备纹理路径）。

use rgpui::{TransferFunction, YuvColorSpace, YuvMatrix, YuvRange, YuvToRgb};

/// 把 ruzora 容器读出的色彩字符串映射为主仓的 [`YuvColorSpace`]。
///
/// 三个维度独立映射，缺失或未识别的维度各自回退到 BT.709 / limited / sRGB：
/// 这样任意组合（如 BT.601 full、BT.2020 PQ）都能表达，且旧片源无 `colr` 盒时
/// 行为与原来的硬编码 BT.709 完全一致。
pub(crate) fn color_space_from_source(
    matrix: Option<&str>,
    range: Option<&str>,
    transfer: Option<&str>,
) -> YuvColorSpace {
    let matrix = match matrix {
        Some("bt601") => YuvMatrix::Bt601,
        Some("bt2020") => YuvMatrix::Bt2020,
        _ => YuvMatrix::Bt709,
    };
    let range = match range {
        Some("full") => YuvRange::Full,
        _ => YuvRange::Limited,
    };
    let transfer = match transfer {
        Some("pq") => TransferFunction::Pq,
        Some("hlg") => TransferFunction::Hlg,
        _ => TransferFunction::Srgb,
    };
    YuvColorSpace::new(matrix, range, transfer)
}

/// 把 ruzora 的 Yuv420p 紧凑三平面（Y + U + V）转成 RGBA 字节（行主序，R,G,B,A）。
///
/// 用 [`YuvToRgb`] 的线性矩阵 + 偏置逐像素转色（矩阵/范围来自容器 `colr`，缺失时
/// 上游已回退 BT.709 limited）。传输函数不在这一步：与非线性 sRGB 字节约定一致，
/// YUV 采样视为已编码值，矩阵只处理电平与色度（同 Windows GPU 路径的 `to_rgb()`）。
/// HDR（PQ/HLG）片源在 CPU 路径只做矩阵转色，不做 OETF——真 HDR 显示要等
/// dma-buf 零拷贝 + 渲染器 transfer 处理。
///
/// 返回长度 = width*height*4；输入数据不足时返回 `None`（不 panic，由调用方记错）。
// 生产调用方只有 Linux 同设备纹理路径（ruzora_linux.rs）；Windows 下仅测试引用，
// 故非 Linux 的 lib 构建会判为死代码，属预期。
#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
pub(crate) fn yuv420_to_rgba(
    data: &[u8],
    width: u32,
    height: u32,
    to_rgb: &YuvToRgb,
) -> Option<Vec<u8>> {
    let (width, height) = (width as usize, height as usize);
    if width == 0 || height == 0 || !width.is_multiple_of(2) || !height.is_multiple_of(2) {
        return None;
    }
    let y_len = width * height;
    let uv_len = y_len / 4;
    if data.len() < y_len + uv_len * 2 {
        return None;
    }
    let (y_plane, rest) = data.split_at(y_len);
    let (u_plane, v_plane) = rest.split_at(uv_len);
    let [m0, m1, m2, m3, m4, m5, m6, m7, m8] = to_rgb.matrix;
    let [b0, b1, b2] = to_rgb.bias;
    const SCALE: f32 = 1.0 / 255.0;
    let chroma_width = width / 2;
    let stride = width * 4;
    let mut out = vec![0u8; y_len * 4];
    // 4:2:0 色度半采样：一行色度对应两行亮度，一组色度对应 2x2 像素。
    // 按 2x2 块处理，色度贡献只算一次，避免逐像素重复换算（debug 构建下明显更快）。
    for row in (0..height).step_by(2) {
        let chroma_row = row / 2;
        let chroma_start = chroma_row * chroma_width;
        let u_row = &u_plane[chroma_start..chroma_start + chroma_width];
        let v_row = &v_plane[chroma_start..chroma_start + chroma_width];
        for (pair, (&u_byte, &v_byte)) in u_row.iter().zip(v_row.iter()).enumerate() {
            let u = f32::from(u_byte) * SCALE;
            let v = f32::from(v_byte) * SCALE;
            let r_base = m1 * u + m2 * v + b0;
            let g_base = m4 * u + m5 * v + b1;
            let b_base = m7 * u + m8 * v + b2;
            let col = pair * 2;
            for dy in 0..2 {
                let y_row = &y_plane[(row + dy) * width..][..width];
                let out_row = &mut out[(row + dy) * stride..][..stride];
                for dx in 0..2 {
                    let y = f32::from(y_row[col + dx]) * SCALE;
                    let dst = (col + dx) * 4;
                    out_row[dst] = to_255(m0 * y + r_base);
                    out_row[dst + 1] = to_255(m3 * y + g_base);
                    out_row[dst + 2] = to_255(m6 * y + b_base);
                    out_row[dst + 3] = 255;
                }
            }
        }
    }
    Some(out)
}

/// 转色结果钳制到 0..=255（负值与超界都截断，避免回绕成噪点）。
#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
fn to_255(value: f32) -> u8 {
    (value.clamp(0.0, 1.0) * 255.0).round() as u8
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn color_space_from_source_maps_and_falls_back() {
        // 无 colr：回退 BT.709 / limited / sRGB，与旧硬编码行为一致。
        let fallback = color_space_from_source(None, None, None);
        assert_eq!(fallback.matrix, YuvMatrix::Bt709);
        assert_eq!(fallback.range, YuvRange::Limited);
        assert_eq!(fallback.transfer, TransferFunction::Srgb);
        // 各维度独立映射。
        let mapped = color_space_from_source(Some("bt601"), Some("full"), Some("srgb"));
        assert_eq!(mapped.matrix, YuvMatrix::Bt601);
        assert_eq!(mapped.range, YuvRange::Full);
        assert_eq!(mapped.transfer, TransferFunction::Srgb);
        let hdr = color_space_from_source(Some("bt2020"), Some("limited"), Some("pq"));
        assert_eq!(hdr.matrix, YuvMatrix::Bt2020);
        assert_eq!(hdr.range, YuvRange::Limited);
        assert_eq!(hdr.transfer, TransferFunction::Pq);
        assert_eq!(
            color_space_from_source(Some("bt2020"), None, Some("hlg")).transfer,
            TransferFunction::Hlg
        );
        // 未知取值逐维回退，不影响其它维度。
        let odd = color_space_from_source(Some("bt999"), Some("weird"), Some("unknown"));
        assert_eq!(odd.matrix, YuvMatrix::Bt709);
        assert_eq!(odd.range, YuvRange::Limited);
        assert_eq!(odd.transfer, TransferFunction::Srgb);
    }

    /// BT.709 limited 的三基准色：黑 / 白 / 中性灰必须落在预期附近。
    #[test]
    fn yuv420_to_rgba_maps_extremes_for_bt709_limited() {
        // 2x2：色度全为中性 128，Y 全为 16（limited 黑）。
        let w = 2u32;
        let h = 2u32;
        let mut data = vec![16u8; 4];
        data.extend_from_slice(&[128, 128]);
        let Some(rgba) = yuv420_to_rgba(&data, w, h, &YuvColorSpace::bt709().to_rgb()) else {
            unreachable!("有效帧应能转色");
        };
        assert_eq!(rgba.len(), 16);
        // 黑：三通道都应在 0 附近，alpha 恒为 255。
        assert!(
            rgba[0] < 8 && rgba[1] < 8 && rgba[2] < 8,
            "黑点应近黑: {rgba:?}"
        );
        assert_eq!(rgba[3], 255);
        // 白：Y=235、中性色度。
        let mut data = vec![235u8; 4];
        data.extend_from_slice(&[128, 128]);
        let Some(rgba) = yuv420_to_rgba(&data, w, h, &YuvColorSpace::bt709().to_rgb()) else {
            unreachable!("有效帧应能转色");
        };
        assert!(
            rgba[0] > 245 && rgba[1] > 245 && rgba[2] > 245,
            "白点应近白: {rgba:?}"
        );
    }

    /// BT.601 与 BT.709 的矩阵差异要在结果里可见（防止矩阵映射写错）。
    #[test]
    fn yuv420_to_rgba_respects_matrix_choice() {
        // 暗部弱色度样本（Y=44, U=V=16）：两矩阵的 G 通道都未钳制、差约 52。
        // 基准色样本会被钳到 0/255，通道差异反而不可见，不能用来区分矩阵。
        let mut data = vec![44u8; 4];
        data.extend_from_slice(&[16, 16]);
        let Some(bt709) = yuv420_to_rgba(&data, 2, 2, &YuvColorSpace::bt709().to_rgb()) else {
            unreachable!("有效帧应能转色");
        };
        // 同数据用 BT.601 矩阵：色度增益不同，G 通道应明显变化。
        let Some(bt601) = yuv420_to_rgba(&data, 2, 2, &YuvColorSpace::bt601().to_rgb()) else {
            unreachable!("有效帧应能转色");
        };
        let g709 = bt709[5] as i32;
        let g601 = bt601[5] as i32;
        assert!(
            g709 > 12 && g709 < 243 && g601 > 12 && g601 < 243,
            "比较样本必须不被钳制: 709={bt709:?} 601={bt601:?}"
        );
        assert!(
            (g709 - g601).abs() > 25,
            "矩阵选择必须可见: 709={bt709:?} 601={bt601:?}"
        );
    }

    #[test]
    fn yuv420_to_rgba_rejects_short_data() {
        assert!(yuv420_to_rgba(&[0u8; 10], 4, 4, &YuvColorSpace::bt709().to_rgb()).is_none());
        assert!(yuv420_to_rgba(&[], 0, 0, &YuvColorSpace::bt709().to_rgb()).is_none());
        // 4:2:0 必须是偶数尺寸；奇数尺寸明确拒绝而不是越界。
        assert!(yuv420_to_rgba(&[16u8; 32], 3, 3, &YuvColorSpace::bt709().to_rgb()).is_none());
    }

    /// 手动基准：720p 一帧 CPU 转色耗时。
    /// `cargo test -p rgpui-video --lib color::tests::yuv420_convert_throughput -- --ignored --nocapture`
    #[test]
    #[ignore]
    fn yuv420_convert_throughput() {
        let (width, height) = (1280u32, 720u32);
        let pixel_count = (width * height) as usize;
        let mut data = vec![16u8; pixel_count];
        data.extend(std::iter::repeat_n(128u8, pixel_count / 2));
        let to_rgb = YuvColorSpace::bt709().to_rgb();
        let iterations = 10;
        let started = std::time::Instant::now();
        for _ in 0..iterations {
            let rgba = yuv420_to_rgba(&data, width, height, &to_rgb);
            std::hint::black_box(rgba);
        }
        let per_frame = started.elapsed().as_secs_f64() / f64::from(iterations);
        println!("720p yuv420_to_rgba: {:.3} ms/frame", per_frame * 1000.0);
    }
}
