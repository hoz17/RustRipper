//! Writes the files of a project into a folder.

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Mutex;

use rayon::prelude::*;
use ripper_io::{Error, Result};

use crate::progress::Progress;
use crate::project::Project;

/// What happened during an export.
#[derive(Default)]
pub struct Report {
    pub written: usize,
    /// The paths of files which could not be created, with the reasons.
    pub failed: Vec<(String, String)>,
}

/// Writes some files of a project with their `.meta` files. The folder is created if it does not exist.
pub fn export(project: &Project, files: &[usize], folder: &Path, progress: &Progress) -> Result<Report> {
    fs::create_dir_all(folder).map_err(|e| Error::new(format!("{}: {e}", folder.display())))?;
    progress.start("Writing files", files.len());
    let report = Mutex::new(Report::default());
    files.par_iter().for_each(|&index| {
        if progress.is_cancelled() {
            return;
        }
        let result =
            project.render(index).and_then(|outputs| outputs.iter().try_for_each(|output| write(folder, &output.path, &output.data)));
        progress.advance();
        let mut report = report.lock().unwrap();
        match result {
            Ok(()) => report.written += 1,
            Err(error) => report.failed.push((project.files[index].path.clone(), error.to_string())),
        }
    });
    progress.check()?;
    let mut report = report.into_inner().unwrap();
    report.failed.sort();
    Ok(report)
}

fn write(folder: &Path, path: &str, data: &[u8]) -> Result<()> {
    let path = target_path(folder, path).ok_or_else(|| Error::new("the path leads out of the folder"))?;
    let result = path.parent().map_or(Ok(()), fs::create_dir_all).and_then(|()| fs::write(&path, data));
    result.map_err(|e| Error::new(e.to_string()))
}

/// The place of a file below the folder. The paths come from the game, so they could contain anything.
fn target_path(folder: &Path, path: &str) -> Option<PathBuf> {
    let is_plain = |part: &str| !part.is_empty() && part != "." && part != ".." && !part.contains(['\\', ':']);
    path.split('/').all(is_plain).then(|| {
        let path = folder.join(path);
        // Windows needs this prefix for long paths.
        if cfg!(windows) && path.as_os_str().len() > 240 && path.is_absolute() && !path.starts_with(r"\\") {
            PathBuf::from(format!(r"\\?\{}", path.display().to_string().replace('/', "\\")))
        } else {
            path
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn paths_stay_in_the_folder() {
        let folder = Path::new("out");
        assert!(target_path(folder, "Assets/a.txt").is_some());
        for path in ["../a", "Assets/../../a", "/a", "C:/a", "Assets/..\\a", ""] {
            assert!(target_path(folder, path).is_none(), "{path}");
        }
    }
}
