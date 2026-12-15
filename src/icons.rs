//! Lazy per-exe icon cache: extracts the exe's icon with the shell and converts it to a Slint image.
use slint::{Image, Rgba8Pixel, SharedPixelBuffer};
use std::collections::HashMap;
use std::ffi::c_void;
use windows_sys::Win32::Graphics::Gdi::{
    CreateCompatibleDC, CreateDIBSection, DeleteDC, DeleteObject, GdiFlush, GetDC, ReleaseDC, SelectObject, BITMAPINFO,
    BITMAPINFOHEADER, DIB_RGB_COLORS,
};
use windows_sys::Win32::UI::Shell::ExtractIconExW;
use windows_sys::Win32::UI::WindowsAndMessaging::{DestroyIcon, DrawIconEx, DI_NORMAL};

type HIcon = *mut c_void;
const SZ: i32 = 32;

fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(Some(0)).collect()
}

/// Render an HICON into a 32x32 straight-alpha RGBA image.
unsafe fn to_image(h: HIcon) -> Option<Image> {
    unsafe {
        let screen = GetDC(std::ptr::null_mut());
        let mem = CreateCompatibleDC(screen);
        let mut bi: BITMAPINFO = std::mem::zeroed();
        bi.bmiHeader = BITMAPINFOHEADER {
            biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
            biWidth: SZ,
            biHeight: -SZ,
            biPlanes: 1,
            biBitCount: 32,
            biCompression: 0,
            biSizeImage: 0,
            biXPelsPerMeter: 0,
            biYPelsPerMeter: 0,
            biClrUsed: 0,
            biClrImportant: 0,
        };
        let mut bits: *mut c_void = std::ptr::null_mut();
        let bmp = CreateDIBSection(mem, &bi, DIB_RGB_COLORS, &mut bits, std::ptr::null_mut(), 0);
        let mut out = None;
        if !bmp.is_null() && !bits.is_null() {
            let old = SelectObject(mem, bmp as _);
            DrawIconEx(mem, 0, 0, h as _, SZ, SZ, 0, std::ptr::null_mut(), DI_NORMAL);
            GdiFlush();
            let px = std::slice::from_raw_parts(bits as *const u8, (SZ * SZ * 4) as usize);
            let has_alpha = px.chunks_exact(4).any(|p| p[3] != 0);
            let mut buf = SharedPixelBuffer::<Rgba8Pixel>::new(SZ as u32, SZ as u32);
            for (dst, p) in buf.make_mut_slice().iter_mut().zip(px.chunks_exact(4)) {
                let (b, g, r, mut a) = (p[0] as u32, p[1] as u32, p[2] as u32, p[3] as u32);
                if !has_alpha {
                    a = if (b | g | r) != 0 { 255 } else { 0 };
                    *dst = Rgba8Pixel { r: r as u8, g: g as u8, b: b as u8, a: a as u8 };
                } else if a == 0 {
                    *dst = Rgba8Pixel { r: 0, g: 0, b: 0, a: 0 };
                } else {
                    // GDI hands back premultiplied alpha
                    let un = |c: u32| ((c * 255 / a).min(255)) as u8;
                    *dst = Rgba8Pixel { r: un(r), g: un(g), b: un(b), a: a as u8 };
                }
            }
            out = Some(Image::from_rgba8(buf));
            SelectObject(mem, old);
        }
        if !bmp.is_null() {
            DeleteObject(bmp as _);
        }
        DeleteDC(mem);
        ReleaseDC(std::ptr::null_mut(), screen);
        out
    }
}

fn load(path: &str, idx: i32) -> Option<Image> {
    unsafe {
        let mut large: HIcon = std::ptr::null_mut();
        let mut small: HIcon = std::ptr::null_mut();
        if ExtractIconExW(wide(path).as_ptr(), idx, &mut large, &mut small, 1) == 0 {
            return None;
        }
        let img = if !large.is_null() { to_image(large) } else { None };
        if !large.is_null() {
            DestroyIcon(large);
        }
        if !small.is_null() {
            DestroyIcon(small);
        }
        img
    }
}

pub struct Icons {
    map: HashMap<String, Option<Image>>,
}

impl Icons {
    pub fn new() -> Self {
        Self { map: HashMap::new() }
    }

    /// The exe's icon, or None when it has none / the path is unknown (e.g. system processes without admin).
    pub fn get(&mut self, path: &str) -> Option<Image> {
        if path.is_empty() {
            return None;
        }
        if let Some(i) = self.map.get(path) {
            return i.clone();
        }
        let img = load(path, 0);
        self.map.insert(path.to_string(), img.clone());
        img
    }

    /// (image, has_icon, initial letter) for list rows; rows without an icon show an initial chip.
    pub fn lookup(&mut self, path: &str, name: &str) -> (Image, bool, slint::SharedString) {
        let ini: String = name.chars().next().map(|c| c.to_uppercase().collect()).unwrap_or_default();
        match self.get(path) {
            Some(i) => (i, true, ini.into()),
            None => (Image::default(), false, ini.into()),
        }
    }
}
