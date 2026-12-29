//! Converts PostScript figures: `eps2pdf FONTS INPUT OUTPUT [INPUT OUTPUT]...`, where FONTS is a
//! folder with TeX's URW fonts.

use std::path::PathBuf;
use std::process::ExitCode;

struct Folder(PathBuf);

impl hlx_ps::FontSource for Folder {
    fn load(&self, name: &str) -> Option<Vec<u8>> {
        let families = std::fs::read_dir(&self.0).ok()?;
        let mut paths = families.flatten().map(|family| family.path().join(name));
        paths.find_map(|path| std::fs::read(path).ok())
    }
}

fn main() -> ExitCode {
    let arguments: Vec<String> = std::env::args().skip(1).collect();
    let Some((fonts, files)) = arguments.split_first() else {
        eprintln!("usage: eps2pdf FONTS INPUT OUTPUT [INPUT OUTPUT]...");
        return ExitCode::FAILURE;
    };
    let fonts = Folder(PathBuf::from(fonts));
    let mut result = ExitCode::SUCCESS;
    for pair in files.as_chunks::<2>().0 {
        let converted = std::fs::read(&pair[0])
            .map_err(|error| error.to_string())
            .and_then(|source| hlx_ps::convert(&source, &fonts).map_err(|error| error.to_string()))
            .and_then(|figure| {
                for warning in &figure.warnings {
                    println!("{}: {warning}", pair[0]);
                }
                std::fs::write(&pair[1], figure.pdf).map_err(|error| error.to_string())
            });
        if let Err(error) = converted {
            println!("{}: error: {error}", pair[0]);
            result = ExitCode::FAILURE;
        }
    }
    result
}
