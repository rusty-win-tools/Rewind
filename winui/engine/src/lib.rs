#[path = r"..\..\..\src\guard.rs"]
mod guard;
pub use guard::tree as check_folder;

pub mod history {
    use crate::thumbnail_adapter as pulse_ui;
    include!(r"..\..\..\src\history.rs");
}

// Keep the shared thumbnail decoder, but supply WinUI pixels instead of a GUI dependency.
mod thumbnail_adapter {
    pub use crate::bitmap as egui;
}

pub mod bitmap {
    pub struct ColorImage {
        pub width: usize,
        pub height: usize,
        pub bgra: Vec<u8>,
    }

    impl ColorImage {
        pub fn from_rgba_unmultiplied([width, height]: [usize; 2], rgba: &[u8]) -> Self {
            let mut bgra = Vec::with_capacity(rgba.len());
            for p in rgba.as_chunks::<4>().0 {
                let scale = |v: u8| ((v as u16 * p[3] as u16 + 127) / 255) as u8;
                bgra.extend_from_slice(&[scale(p[2]), scale(p[1]), scale(p[0]), p[3]]);
            }
            Self {
                width,
                height,
                bgra,
            }
        }
    }
}

#[cfg(test)]
fn fixture() -> tempfile::TempDir {
    tempfile::Builder::new()
        .prefix("rewind-fixture-")
        .tempdir_in(std::env::current_dir().unwrap())
        .unwrap()
}
