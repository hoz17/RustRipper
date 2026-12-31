//! Writes the files of a project into a folder.

use std::collections::HashSet;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Mutex;

use rayon::prelude::*;
use ripper_io::{Error, Result};

use crate::options::ExportOptions;
use crate::progress::Progress;
use crate::project::{EXTRA_FOLDER, FileKind, Output, Project};

/// What happened during an export.
#[derive(Default)]
pub struct Report {
    pub written: usize,
    /// The paths of files which could not be created, with the reasons.
    pub failed: Vec<(String, String)>,
    /// The paths of files in which something is missing, with the reasons
    pub incomplete: Vec<(String, String)>,
    /// The paths of the C# files which were written
    pub scripts: Vec<String>,
}

/// Writes some files of a project. The folder is created if it does not exist.
pub fn export(project: &Project, files: &[usize], folder: &Path, options: &ExportOptions, progress: &Progress) -> Result<Report> {
    fs::create_dir_all(folder).map_err(|e| Error::new(format!("{}: {e}", folder.display())))?;
    progress.start("Writing files", files.len());
    let report = Mutex::new(Report::default());
    files.par_iter().for_each(|&index| {
        if progress.is_cancelled() {
            return;
        }
        let write_all = |outputs: Vec<Output>| outputs.iter().try_for_each(|output| write(folder, &output.path, &output.data));
        let mut problem = None;
        let result = project.render(index, options).and_then(|mut outputs| {
            problem = outputs.iter_mut().find_map(|output| output.problem.take());
            write_all(outputs)
        });
        // The project is complete without the additional file, so it does not matter for the other ones.
        let extra = project.extra_output(index, options).map(|output| output.and_then(|output| write_all(vec![output])));
        progress.advance();
        let mut report = report.lock().unwrap();
        match result {
            Ok(()) => {
                report.written += 1;
                let path = &project.files[index].path;
                report.incomplete.extend(problem.map(|problem| (path.clone(), problem)));
                if path.ends_with(".cs") {
                    report.scripts.push(path.clone());
                }
            }
            Err(error) => report.failed.push((project.files[index].path.clone(), error.to_string())),
        }
        if let Some(Err(error)) = extra {
            report.failed.push((format!("{EXTRA_FOLDER}/{}", project.files[index].path), error.to_string()));
        }
    });
    progress.check()?;
    let mut report = report.into_inner().unwrap();
    write_late_scripts(project, files, folder, &mut report);
    report.failed.sort();
    report.incomplete.sort();
    report.scripts.sort();
    Ok(report)
}

/// Replaces scripts which had to change because of others.
fn write_late_scripts(project: &Project, files: &[usize], folder: &Path, report: &mut Report) {
    if !files.iter().any(|&i| project.files[i].kind == FileKind::Script) {
        return;
    }
    let written: HashSet<&str> = files.iter().map(|&i| project.files[i].path.as_str()).collect();
    let all: HashSet<&str> = project.files.iter().map(|f| f.path.as_str()).collect();
    for file in project.late_scripts() {
        let parent = file.path.rsplit_once('/').map_or("", |(parent, _)| parent);
        let is_near = |path: &&str| path.strip_prefix(parent).is_some_and(|rest| rest.starts_with('/'));
        let is_new = !all.contains(file.path.as_str());
        // A folder which only exists for the exported scripts
        let is_wanted = || written.iter().any(is_near) || !all.iter().any(is_near);
        if !written.contains(file.path.as_str()) && !(is_new && is_wanted()) {
            continue;
        }
        match write(folder, &file.path, &file.data) {
            Ok(()) => {
                report.written += usize::from(is_new);
                if file.path.ends_with(".cs") && !written.contains(file.path.as_str()) {
                    report.scripts.push(file.path);
                }
            }
            Err(error) => report.failed.push((file.path, error.to_string())),
        }
    }
}

/// Writes a file below a folder. The path comes from the game.
pub fn write(folder: &Path, path: &str, data: &[u8]) -> Result<()> {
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
