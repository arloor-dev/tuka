use crate::models::{AxNode, CtlError, CtlResult, ScreenshotResult, WindowInfo};
use crate::window_manager::{hwnd_from_id, physical_window_rect, raw_window_rect};
use std::fs::File;
use std::io::BufWriter;
use std::path::Path;
use windows::Win32::Graphics::Gdi::{
    BI_RGB, BITMAPINFO, BITMAPINFOHEADER, BitBlt, CreateCompatibleBitmap, CreateCompatibleDC,
    DIB_RGB_COLORS, DeleteDC, DeleteObject, GetDC, GetDIBits, ReleaseDC, SRCCOPY, SelectObject,
};
use windows::Win32::Storage::Xps::{PRINT_WINDOW_FLAGS, PrintWindow};

const PW_RENDERFULLCONTENT: u32 = 0x0000_0002;

struct RgbaImage {
    width: u32,
    height: u32,
    data: Vec<u8>, // RGBA8 row-major top-down
}

impl RgbaImage {
    fn blend_pixel(&mut self, x: i32, y: i32, r: u8, g: u8, b: u8, alpha: f32) {
        if x < 0 || y < 0 || x >= self.width as i32 || y >= self.height as i32 {
            return;
        }
        let idx = ((y as u32 * self.width + x as u32) * 4) as usize;
        let inv = 1.0 - alpha;
        self.data[idx] = (r as f32 * alpha + self.data[idx] as f32 * inv).round() as u8;
        self.data[idx + 1] = (g as f32 * alpha + self.data[idx + 1] as f32 * inv).round() as u8;
        self.data[idx + 2] = (b as f32 * alpha + self.data[idx + 2] as f32 * inv).round() as u8;
        self.data[idx + 3] = 255;
    }

    fn fill_rect(&mut self, x: i32, y: i32, w: i32, h: i32, r: u8, g: u8, b: u8, alpha: f32) {
        for yy in y..(y + h) {
            for xx in x..(x + w) {
                self.blend_pixel(xx, yy, r, g, b, alpha);
            }
        }
    }

    fn stroke_rect(
        &mut self,
        x: i32,
        y: i32,
        w: i32,
        h: i32,
        thickness: i32,
        r: u8,
        g: u8,
        b: u8,
        alpha: f32,
    ) {
        self.fill_rect(x, y, w, thickness, r, g, b, alpha);
        self.fill_rect(x, y + h - thickness, w, thickness, r, g, b, alpha);
        self.fill_rect(x, y + thickness, thickness, (h - 2 * thickness).max(0), r, g, b, alpha);
        self.fill_rect(
            x + w - thickness,
            y + thickness,
            thickness,
            (h - 2 * thickness).max(0),
            r,
            g,
            b,
            alpha,
        );
    }

    fn draw_text(&mut self, x: i32, y: i32, text: &str, r: u8, g: u8, b: u8) {
        let mut cursor_x = x;
        for ch in text.chars() {
            let glyph = bitmap_glyph(ch);
            for (row, &bits) in glyph.iter().enumerate() {
                for col in 0..5 {
                    if (bits & (1 << (4 - col))) != 0 {
                        self.blend_pixel(cursor_x + col, y + row as i32, r, g, b, 1.0);
                    }
                }
            }
            cursor_x += 6;
        }
    }

    fn resize_bilinear(&self, new_w: u32, new_h: u32) -> RgbaImage {
        if new_w == self.width && new_h == self.height {
            return RgbaImage {
                width: self.width,
                height: self.height,
                data: self.data.clone(),
            };
        }
        let mut out = vec![0u8; (new_w * new_h * 4) as usize];
        let sx_ratio = self.width as f64 / new_w as f64;
        let sy_ratio = self.height as f64 / new_h as f64;
        for ny in 0..new_h {
            let fy = (ny as f64 + 0.5) * sy_ratio - 0.5;
            let y0 = fy.floor().clamp(0.0, (self.height - 1) as f64) as u32;
            let y1 = (y0 + 1).min(self.height - 1);
            let wy = (fy - y0 as f64).clamp(0.0, 1.0);
            for nx in 0..new_w {
                let fx = (nx as f64 + 0.5) * sx_ratio - 0.5;
                let x0 = fx.floor().clamp(0.0, (self.width - 1) as f64) as u32;
                let x1 = (x0 + 1).min(self.width - 1);
                let wx = (fx - x0 as f64).clamp(0.0, 1.0);

                let i00 = ((y0 * self.width + x0) * 4) as usize;
                let i10 = ((y0 * self.width + x1) * 4) as usize;
                let i01 = ((y1 * self.width + x0) * 4) as usize;
                let i11 = ((y1 * self.width + x1) * 4) as usize;
                let oi = ((ny * new_w + nx) * 4) as usize;

                for c in 0..4 {
                    let top = self.data[i00 + c] as f64 * (1.0 - wx) + self.data[i10 + c] as f64 * wx;
                    let bot = self.data[i01 + c] as f64 * (1.0 - wx) + self.data[i11 + c] as f64 * wx;
                    out[oi + c] = (top * (1.0 - wy) + bot * wy).round().clamp(0.0, 255.0) as u8;
                }
            }
        }
        RgbaImage {
            width: new_w,
            height: new_h,
            data: out,
        }
    }

    fn crop(&self, cx: u32, cy: u32, cw: u32, ch: u32) -> RgbaImage {
        let cx = cx.min(self.width.saturating_sub(1));
        let cy = cy.min(self.height.saturating_sub(1));
        let cw = cw.min(self.width - cx).max(1);
        let ch = ch.min(self.height - cy).max(1);
        let mut out = vec![0u8; (cw * ch * 4) as usize];
        for row in 0..ch {
            let src_start = (((cy + row) * self.width + cx) * 4) as usize;
            let dst_start = ((row * cw) * 4) as usize;
            let len = (cw * 4) as usize;
            out[dst_start..dst_start + len].copy_from_slice(&self.data[src_start..src_start + len]);
        }
        RgbaImage {
            width: cw,
            height: ch,
            data: out,
        }
    }

    fn is_all_black(&self) -> bool {
        // Sample every 16th pixel for speed
        let step = 64;
        let mut i = 0;
        while i + 2 < self.data.len() {
            if self.data[i] != 0 || self.data[i + 1] != 0 || self.data[i + 2] != 0 {
                return false;
            }
            i += step;
        }
        true
    }
}

pub fn capture_window(
    window: &WindowInfo,
    out_path: &str,
    retina: bool,
    annotate_nodes: &[AxNode],
    draw_grid: bool,
) -> CtlResult<ScreenshotResult> {
    let hwnd = hwnd_from_id(window.window_id);
    let raw_rect = raw_window_rect(hwnd)
        .ok_or_else(|| CtlError::new("capture_failed", "无法获取目标窗口尺寸。"))?;
    let raw_w = (raw_rect.right - raw_rect.left).max(1) as u32;
    let raw_h = (raw_rect.bottom - raw_rect.top).max(1) as u32;

    let (mut img, method) = match capture_print_window(hwnd, raw_w, raw_h) {
        Ok(captured) if !captured.is_all_black() => (captured, "printwindow".to_string()),
        _ if window.is_on_screen => {
            let fallback = capture_bitblt(raw_rect.left, raw_rect.top, raw_w, raw_h)?;
            (fallback, "bitblt".to_string())
        }
        _ => return Err(CtlError::new("capture_failed", "目标窗口不在屏幕上，且未提供可用的窗口图像。")),
    };

    // Crop out invisible Windows DWM drop-shadow borders if DWM extended bounds are inset
    if let Some(ext) = physical_window_rect(hwnd) {
        let dx = (ext.left - raw_rect.left).max(0) as u32;
        let dy = (ext.top - raw_rect.top).max(0) as u32;
        let cw = (ext.right - ext.left).max(1) as u32;
        let ch = (ext.bottom - ext.top).max(1) as u32;
        if dx > 0 || dy > 0 || cw < img.width || ch < img.height {
            img = img.crop(dx, dy, cw, ch);
        }
    }

    // Unless --retina is passed, scale to 1x logical DIP dimensions so screenshot pixels == click coords 1:1
    if !retina {
        let target_w = window.bounds.w.round().max(1.0) as u32;
        let target_h = window.bounds.h.round().max(1.0) as u32;
        if target_w != img.width || target_h != img.height {
            img = img.resize_bilinear(target_w, target_h);
        }
    }

    if draw_grid || !annotate_nodes.is_empty() {
        render_overlay(&mut img, window, annotate_nodes, draw_grid);
    }

    let path = Path::new(out_path);
    if let Some(parent) = path.parent() {
        if !parent.as_os_str().is_empty() {
            let _ = std::fs::create_dir_all(parent);
        }
    }
    write_png(path, &img)?;

    Ok(ScreenshotResult {
        window: window.clone(),
        path: out_path.to_string(),
        width: img.width,
        height: img.height,
        capture_method: method,
        annotated: !annotate_nodes.is_empty(),
        grid: draw_grid,
        node_count: annotate_nodes.len(),
    })
}

fn capture_print_window(
    hwnd: windows::Win32::Foundation::HWND,
    width: u32,
    height: u32,
) -> CtlResult<RgbaImage> {
    unsafe {
        let screen_dc = GetDC(None);
        let mem_dc = CreateCompatibleDC(Some(screen_dc));
        let bmp = CreateCompatibleBitmap(screen_dc, width as i32, height as i32);
        let old = SelectObject(mem_dc, bmp.into());

        let ok = PrintWindow(hwnd, mem_dc, PRINT_WINDOW_FLAGS(PW_RENDERFULLCONTENT)).as_bool()
            || PrintWindow(hwnd, mem_dc, PRINT_WINDOW_FLAGS(0)).as_bool();

        let res = if ok {
            read_dib_rgba(mem_dc, bmp, width, height)
        } else {
            Err(CtlError::new("capture_failed", "PrintWindow 调用失败。"))
        };

        SelectObject(mem_dc, old);
        let _ = DeleteObject(bmp.into());
        let _ = DeleteDC(mem_dc);
        ReleaseDC(None, screen_dc);
        res
    }
}

fn capture_bitblt(left: i32, top: i32, width: u32, height: u32) -> CtlResult<RgbaImage> {
    unsafe {
        let screen_dc = GetDC(None);
        let mem_dc = CreateCompatibleDC(Some(screen_dc));
        let bmp = CreateCompatibleBitmap(screen_dc, width as i32, height as i32);
        let old = SelectObject(mem_dc, bmp.into());

        let blt_ok = BitBlt(
            mem_dc,
            0,
            0,
            width as i32,
            height as i32,
            Some(screen_dc),
            left,
            top,
            SRCCOPY,
        )
        .is_ok();

        let res = if blt_ok {
            read_dib_rgba(mem_dc, bmp, width, height)
        } else {
            Err(CtlError::new("capture_failed", "BitBlt 截屏失败。"))
        };

        SelectObject(mem_dc, old);
        let _ = DeleteObject(bmp.into());
        let _ = DeleteDC(mem_dc);
        ReleaseDC(None, screen_dc);
        res
    }
}

unsafe fn read_dib_rgba(
    dc: windows::Win32::Graphics::Gdi::HDC,
    bmp: windows::Win32::Graphics::Gdi::HBITMAP,
    width: u32,
    height: u32,
) -> CtlResult<RgbaImage> {
    let mut bmi = BITMAPINFO {
        bmiHeader: BITMAPINFOHEADER {
            biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
            biWidth: width as i32,
            biHeight: -(height as i32), // top-down DIB
            biPlanes: 1,
            biBitCount: 32,
            biCompression: BI_RGB.0,
            ..Default::default()
        },
        ..Default::default()
    };

    let mut bgra = vec![0u8; (width * height * 4) as usize];
    let lines = unsafe {
        GetDIBits(
            dc,
            bmp,
            0,
            height,
            Some(bgra.as_mut_ptr() as *mut _),
            &mut bmi,
            DIB_RGB_COLORS,
        )
    };
    if lines == 0 {
        return Err(CtlError::new("capture_decode_failed", "GetDIBits 读取像素失败。"));
    }

    // Convert BGRA -> RGBA (opaque alpha)
    for chunk in bgra.chunks_exact_mut(4) {
        chunk.swap(0, 2);
        chunk[3] = 255;
    }

    Ok(RgbaImage {
        width,
        height,
        data: bgra,
    })
}

fn render_overlay(img: &mut RgbaImage, window: &WindowInfo, nodes: &[AxNode], draw_grid: bool) {
    let scale_x = if window.bounds.w > 0.0 {
        img.width as f64 / window.bounds.w
    } else {
        1.0
    };
    let scale_y = if window.bounds.h > 0.0 {
        img.height as f64 / window.bounds.h
    } else {
        1.0
    };

    if draw_grid {
        let mut x = 100.0;
        while x < window.bounds.w {
            let px = (x * scale_x).round() as i32;
            img.fill_rect(px, 0, 1, img.height as i32, 51, 191, 255, 0.28);
            let label = format!("{}", x as i32);
            let pill_w = (label.len() as i32 * 6 + 6).max(26);
            img.fill_rect(px + 2, 2, pill_w, 13, 13, 25, 46, 0.78);
            img.draw_text(px + 5, 5, &label, 51, 220, 255);
            x += 100.0;
        }
        let mut y = 100.0;
        while y < window.bounds.h {
            let py = (y * scale_y).round() as i32;
            img.fill_rect(0, py, img.width as i32, 1, 51, 191, 255, 0.28);
            let label = format!("{}", y as i32);
            let pill_w = (label.len() as i32 * 6 + 6).max(26);
            img.fill_rect(2, py + 2, pill_w, 13, 13, 25, 46, 0.78);
            img.draw_text(5, py + 5, &label, 51, 220, 255);
            y += 100.0;
        }
    }

    const PALETTE: [(u8, u8, u8); 5] = [
        (242, 71, 64),  // red
        (41, 166, 245), // blue
        (46, 199, 115), // green
        (245, 158, 31), // orange
        (173, 92, 242), // purple
    ];

    for (idx, node) in nodes.iter().enumerate() {
        let (r, g, b) = PALETTE[idx % PALETTE.len()];
        let rx = (node.frame.x * scale_x).round() as i32;
        let ry = (node.frame.y * scale_y).round() as i32;
        let rw = (node.frame.w * scale_x).round().max(4.0) as i32;
        let rh = (node.frame.h * scale_y).round().max(4.0) as i32;

        img.stroke_rect(rx, ry, rw, rh, 2, r, g, b, 0.92);

        let label = &node.node_ref;
        let pill_w = label.len() as i32 * 6 + 6;
        let pill_h = 13;
        let pill_x = rx.clamp(2, (img.width as i32 - pill_w - 2).max(2));
        let pill_y = (ry - pill_h).clamp(2, (img.height as i32 - pill_h - 2).max(2));
        img.fill_rect(pill_x, pill_y, pill_w, pill_h, r, g, b, 0.92);
        img.draw_text(pill_x + 3, pill_y + 3, label, 255, 255, 255);
    }
}

fn write_png(path: &Path, img: &RgbaImage) -> CtlResult<()> {
    let file = File::create(path)
        .map_err(|e| CtlError::new("write_png_failed", format!("创建 PNG 文件失败：{e}")))?;
    let w = BufWriter::new(file);
    let mut encoder = png::Encoder::new(w, img.width, img.height);
    encoder.set_color(png::ColorType::Rgba);
    encoder.set_depth(png::BitDepth::Eight);
    let mut writer = encoder
        .write_header()
        .map_err(|e| CtlError::new("write_png_failed", format!("写入 PNG 头失败：{e}")))?;
    writer
        .write_image_data(&img.data)
        .map_err(|e| CtlError::new("write_png_failed", format!("写入 PNG 像素失败：{e}")))?;
    Ok(())
}

/// Compact 5x7 pixel font for crisp zero-dependency overlay labels (`0-9`, `@`, `e`, `-`).
fn bitmap_glyph(ch: char) -> [u8; 7] {
    match ch {
        '0' => [0b01110, 0b10001, 0b10011, 0b10101, 0b11001, 0b10001, 0b01110],
        '1' => [0b00100, 0b01100, 0b00100, 0b00100, 0b00100, 0b00100, 0b01110],
        '2' => [0b01110, 0b10001, 0b00001, 0b00110, 0b01000, 0b10000, 0b11111],
        '3' => [0b11110, 0b00001, 0b00001, 0b01110, 0b00001, 0b00001, 0b11110],
        '4' => [0b00010, 0b00110, 0b01010, 0b10010, 0b11111, 0b00010, 0b00010],
        '5' => [0b11111, 0b10000, 0b11110, 0b00001, 0b00001, 0b10001, 0b01110],
        '6' => [0b01110, 0b10000, 0b11110, 0b10001, 0b10001, 0b10001, 0b01110],
        '7' => [0b11111, 0b00001, 0b00010, 0b00100, 0b01000, 0b01000, 0b01000],
        '8' => [0b01110, 0b10001, 0b10001, 0b01110, 0b10001, 0b10001, 0b01110],
        '9' => [0b01110, 0b10001, 0b10001, 0b01111, 0b00001, 0b00001, 0b01110],
        '@' => [0b01110, 0b10001, 0b10111, 0b10101, 0b10110, 0b10000, 0b01110],
        'e' | 'E' => [0b00000, 0b00000, 0b01110, 0b10001, 0b11111, 0b10000, 0b01110],
        '-' => [0b00000, 0b00000, 0b00000, 0b11111, 0b00000, 0b00000, 0b00000],
        _ => [0; 7],
    }
}
