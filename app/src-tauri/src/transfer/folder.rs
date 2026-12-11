//! Copying a whole folder, sub-folders and all, from the computer or a
//! sampler's disk to the computer, a disk folder or a sampler's memory.
//!
//! Only `.wav`, `.akp` and `.akm` files are copied, and only folders that
//! hold some (at any depth) are made. To a folder, the tree arrives as it
//! was: the folder itself goes inside the destination. To memory, the files
//! of every level are loaded, samples first so the programs find them; on
//! the sampler the folder is on, the sampler loads each file itself.
//!
//! With `replace` off, files (or memory items) already there are skipped.

use std::collections::HashSet;
use std::fs;
use std::path::Path;

use s5k::disk::LoadMode;

use super::{
    Found, Kind, Place, Progress, Request, Source, TransferResult, fetch, key, list_place, on, order, stem,
    store,
};
use crate::disk::{self, DiskPos};
use crate::samplers::Samplers;
use crate::worker::{CmdResult, Session};

/// The most files one folder transfer copies: dropping a huge folder by
/// mistake fails at once instead of filling the queue for hours.
pub const MAX_FILES: usize = 5000;

/// A file to copy: the folder it is in, relative to the copied folder.
#[derive(Clone, Debug)]
struct TreeFile {
    dir: Vec<String>,
    name: String,
    kind: Kind,
    size: Option<u64>,
}

impl TreeFile {
    /// `SUB/Kick.wav`, for the queue and the result.
    fn rel(&self) -> String {
        self.dir.iter().map(|d| format!("{d}/")).collect::<String>() + &self.name
    }
}

/// A folder's contents. `dirs` starts with the folder itself (`[]`) and
/// lists each folder before the ones inside it.
#[derive(Default, Debug)]
struct Tree {
    dirs: Vec<Vec<String>>,
    files: Vec<TreeFile>,
}

impl Tree {
    fn push_file(&mut self, file: TreeFile) -> CmdResult<()> {
        self.files.push(file);
        if self.files.len() > MAX_FILES {
            return Err(format!(
                "the folder holds more than {MAX_FILES} .wav, .akp and .akm files; copy its sub-folders one at a time"
            ));
        }
        Ok(())
    }

    /// Drops folders with nothing to copy in them, at any depth.
    fn prune(&mut self) {
        let files = &self.files;
        self.dirs
            .retain(|d| d.is_empty() || files.iter().any(|f| f.dir.starts_with(d)));
    }
}

fn mac_tree(root: &Path) -> CmdResult<Tree> {
    fn walk(dir: &Path, rel: Vec<String>, tree: &mut Tree) -> CmdResult<()> {
        let mut entries: Vec<_> = fs::read_dir(dir)
            .map_err(|e| format!("cannot open {}: {e}", dir.display()))?
            .flatten()
            .filter(|e| !e.file_name().to_string_lossy().starts_with('.'))
            .collect();
        entries.sort_by_key(|e| e.file_name().to_string_lossy().to_lowercase());
        tree.dirs.push(rel.clone());
        let mut subdirs = Vec::new();
        for e in entries {
            let name = e.file_name().to_string_lossy().into_owned();
            // Not followed through links, so a link cannot loop.
            let Ok(meta) = e.metadata() else { continue };
            if meta.is_dir() {
                subdirs.push((e.path(), name));
            } else if let Some(kind) = Kind::from_name(&name) {
                tree.push_file(TreeFile {
                    dir: rel.clone(),
                    name,
                    kind,
                    size: Some(meta.len()),
                })?;
            }
        }
        for (path, name) in subdirs {
            let mut sub = rel.clone();
            sub.push(name);
            walk(&path, sub, tree)?;
        }
        Ok(())
    }
    let mut tree = Tree::default();
    walk(root, Vec::new(), &mut tree)?;
    Ok(tree)
}

fn disk_tree(session: &mut Session, disk: u16, root: &[String]) -> CmdResult<Tree> {
    fn walk(
        session: &mut Session,
        disk: u16,
        root: &[String],
        rel: Vec<String>,
        tree: &mut Tree,
    ) -> CmdResult<()> {
        let path = [root, &rel].concat();
        let listing = disk::list(session, &DiskPos { disk, path }, true)?;
        tree.dirs.push(rel.clone());
        for f in listing.files {
            if let Some(kind) = Kind::from_name(&f.name) {
                tree.push_file(TreeFile {
                    dir: rel.clone(),
                    name: f.name,
                    kind,
                    size: f.size,
                })?;
            }
        }
        for name in listing.folders {
            let mut sub = rel.clone();
            sub.push(name);
            walk(session, disk, root, sub, tree)?;
        }
        Ok(())
    }
    let mut tree = Tree::default();
    walk(session, disk, root, Vec::new(), &mut tree)?;
    Ok(tree)
}

/// The copied folder's name, and the place a file in its sub-folder `dir` is in.
struct Origin {
    source: Source,
    name: String,
}

impl Origin {
    fn new(source: &Source) -> CmdResult<Self> {
        let name = match source {
            Source::MacFolder { path } => path.file_name().map(|n| n.to_string_lossy().into_owned()),
            Source::DiskFolder { path, .. } => path.last().cloned(),
            _ => None,
        }
        .ok_or("not a folder")?;
        Ok(Self {
            source: source.clone(),
            name,
        })
    }

    /// Where the folder's own place is: the sampler's thread or the computer.
    fn place(&self) -> Place {
        self.at(&[])
    }

    fn at(&self, dir: &[String]) -> Place {
        match &self.source {
            Source::MacFolder { path } => Place::Mac {
                folder: dir.iter().fold(path.clone(), |p, d| p.join(d)),
            },
            Source::DiskFolder { sampler, disk, path } => Place::Disk {
                sampler: *sampler,
                disk: *disk,
                path: [path.as_slice(), dir].concat(),
            },
            _ => unreachable!(),
        }
    }
}

/// Refuses copies that make no sense: to the computer from the computer,
/// into the folder it is already in, or into itself.
fn check(source: &Source, dest: &Place) -> CmdResult<()> {
    match (source, dest) {
        (Source::MacFolder { .. }, Place::Mac { .. }) => {
            Err("use the Finder to copy folders on the computer".into())
        }
        (
            Source::DiskFolder { sampler, disk, path },
            Place::Disk {
                sampler: s,
                disk: d,
                path: p,
            },
        ) if sampler == s && disk == d => {
            if p.as_slice() == &path[..path.len().saturating_sub(1)] {
                Err("it is already there".into())
            } else if p.starts_with(path) {
                Err("a folder cannot go inside itself".into())
            } else {
                Ok(())
            }
        }
        _ => Ok(()),
    }
}

/// Copies the folder in `req.source` to `req.dest`.
pub async fn run(samplers: &Samplers, req: Request, progress: Progress) -> CmdResult<TransferResult> {
    let dest = req.dest.clone();
    check(&req.source, &dest)?;
    let origin = Origin::new(&req.source)?;
    let mut tree = match &req.source {
        Source::MacFolder { path } => {
            let p = path.clone();
            on(samplers, &origin.place(), move |_| mac_tree(&p)).await?
        }
        Source::DiskFolder { disk, path, .. } => {
            let (disk, path) = (*disk, path.clone());
            on(samplers, &origin.place(), move |s| {
                disk_tree(s.ok_or("no sampler")?, disk, &path)
            })
            .await?
        }
        _ => unreachable!(),
    };
    tree.prune();

    // Bytes cross the wire once per sampler end.
    let wire = origin.place().sampler().is_some() as u64 + dest.sampler().is_some() as u64;
    let known = tree.files.iter().all(|f| f.size.is_some());
    let total = known.then(|| wire.max(1) * tree.files.iter().filter_map(|f| f.size).sum::<u64>());
    progress.start(total, tree.files.len() as u32);

    let result = match &dest {
        Place::Memory { .. } => into_memory(samplers, &origin, tree, &dest, req.replace, &progress).await?,
        _ => into_folder(samplers, &origin, tree, &dest, req.replace, &progress).await?,
    };
    progress.finish();
    Ok(result)
}

/// The tree goes inside `dest` as a folder of the same name.
async fn into_folder(
    samplers: &Samplers,
    origin: &Origin,
    tree: Tree,
    dest: &Place,
    replace: bool,
    progress: &Progress,
) -> CmdResult<TransferResult> {
    let mut result = TransferResult::default();
    // Make the folders, and see what is in them already (lower case).
    let (d, dirs, name) = (dest.clone(), tree.dirs.clone(), origin.name.clone());
    let existing: Vec<HashSet<String>> =
        on(samplers, dest, move |s| make_folders(&d, s, &name, &dirs)).await?;
    if let Place::Mac { folder } = dest {
        result.paths.push(folder.join(&origin.name));
    }

    for f in tree.files {
        let i = tree.dirs.iter().position(|d| *d == f.dir).unwrap_or(0);
        if existing[i].contains(&f.name.to_lowercase()) && !replace {
            result.skipped.push(f.rel());
            continue;
        }
        progress.begin(&f.rel());
        let bytes = read(samplers, origin, &f, progress).await?;
        let (d, pr, file) = (inside(dest, &origin.name, &f.dir), progress.clone(), f.clone());
        on(samplers, &d.clone(), move |s| {
            write(&d, s, &file.name, &bytes, &pr)
        })
        .await
        .map_err(|e| format!("{}: {e}", f.rel()))?;
        result.done.push(f.rel());
    }
    Ok(result)
}

/// `dest` / `name` / `dir`.
fn inside(dest: &Place, name: &str, dir: &[String]) -> Place {
    match dest {
        Place::Mac { folder } => Place::Mac {
            folder: dir.iter().fold(folder.join(name), |p, d| p.join(d)),
        },
        Place::Disk { sampler, disk, path } => {
            let mut path = path.clone();
            path.push(name.to_string());
            path.extend(dir.iter().cloned());
            Place::Disk {
                sampler: *sampler,
                disk: *disk,
                path,
            }
        }
        Place::Memory { .. } => dest.clone(),
    }
}

/// Makes `name` and its sub-folders `dirs` inside `dest` where missing;
/// returns the (lower-case) file names already in each.
fn make_folders(
    dest: &Place,
    session: Option<&mut Session>,
    name: &str,
    dirs: &[Vec<String>],
) -> CmdResult<Vec<HashSet<String>>> {
    let mut out = Vec::with_capacity(dirs.len());
    match dest {
        Place::Mac { .. } => {
            for dir in dirs {
                let Place::Mac { folder } = inside(dest, name, dir) else {
                    unreachable!()
                };
                fs::create_dir_all(&folder)
                    .map_err(|e| format!("cannot create {}: {e}", folder.display()))?;
                out.push(mac_files(&folder));
            }
        }
        Place::Disk { .. } => {
            let session = session.ok_or("no sampler")?;
            for dir in dirs {
                let Place::Disk { disk, path, .. } = inside(dest, name, dir) else {
                    unreachable!()
                };
                let (last, parent) = path.split_last().expect("inside() adds the folder's name");
                let up = DiskPos {
                    disk,
                    path: parent.to_vec(),
                };
                let there = disk::list(session, &up, false)?;
                if !there.folders.iter().any(|f| f.eq_ignore_ascii_case(last)) {
                    disk::at(session, &up, |dev| dev.create_folder(last))
                        .map_err(|e| format!("cannot create folder {last}: {e}"))?;
                }
                let listing = disk::list(session, &DiskPos { disk, path }, false)?;
                out.push(listing.files.into_iter().map(|f| f.name.to_lowercase()).collect());
            }
        }
        Place::Memory { .. } => unreachable!(),
    }
    Ok(out)
}

fn mac_files(folder: &Path) -> HashSet<String> {
    fs::read_dir(folder)
        .map(|it| {
            it.flatten()
                .map(|e| e.file_name().to_string_lossy().to_lowercase())
                .collect()
        })
        .unwrap_or_default()
}

/// A file's bytes, from wherever the folder is. Counts the bytes when they
/// came from a sampler.
async fn read(samplers: &Samplers, origin: &Origin, f: &TreeFile, progress: &Progress) -> CmdResult<Vec<u8>> {
    let place = origin.at(&f.dir);
    let found = Found {
        kind: f.kind,
        file: f.name.clone(),
        index: None,
        size: f.size,
    };
    let (p, pr) = (place.clone(), progress.clone());
    let bytes = on(samplers, &place, move |s| fetch(&p, s, &found, &pr))
        .await
        .map_err(|e| format!("{}: {e}", f.rel()))?;
    if place.sampler().is_some() {
        progress.end(bytes.len() as u64);
    }
    Ok(bytes)
}

/// Writes a file into a folder under its own name.
fn write(
    place: &Place,
    session: Option<&mut Session>,
    name: &str,
    bytes: &[u8],
    progress: &Progress,
) -> CmdResult<()> {
    let p = progress.clone();
    let mut on_bytes = move |done: u64, _total: Option<u64>| p.bytes(done);
    match place {
        Place::Mac { folder } => {
            let path = folder.join(name);
            fs::write(&path, bytes).map_err(|e| format!("cannot write {}: {e}", path.display()))?;
        }
        Place::Disk { .. } => {
            disk::at(session.ok_or("no sampler")?, &place.disk_pos().unwrap(), |dev| {
                dev.put_to_disk(name, bytes, &mut on_bytes)
            })?;
            progress.end(bytes.len() as u64);
        }
        Place::Memory { .. } => unreachable!(),
    }
    Ok(())
}

/// Every file of the tree into memory, samples first.
async fn into_memory(
    samplers: &Samplers,
    origin: &Origin,
    mut tree: Tree,
    dest: &Place,
    replace: bool,
    progress: &Progress,
) -> CmdResult<TransferResult> {
    let mut result = TransferResult::default();
    let d = dest.clone();
    let mut existing: HashSet<String> = on(samplers, dest, move |s| list_place(&d, s))
        .await?
        .into_keys()
        .collect();
    tree.files.sort_by_key(|f| order(f.kind));
    // On the folder's own sampler, the sampler loads each file itself.
    let local =
        matches!(origin.source, Source::DiskFolder { sampler, .. } if Some(sampler) == dest.sampler());

    for f in tree.files {
        let item = key(f.kind, stem(&f.name));
        if existing.contains(&item) && !replace {
            result.skipped.push(f.rel());
            continue;
        }
        progress.begin(&f.rel());
        if local {
            let Place::Disk { disk, path, .. } = origin.at(&f.dir) else {
                unreachable!()
            };
            let name = f.name.clone();
            samplers
                .worker(dest.sampler())?
                .call(move |s| {
                    disk::at(s, &DiskPos { disk, path }, |dev| {
                        dev.load_file(&name, LoadMode::Normal, false)
                    })
                })
                .await
                .map_err(|e| format!("{}: {e}", f.rel()))?;
            progress.end(f.size.unwrap_or(0));
        } else {
            let bytes = read(samplers, origin, &f, progress).await?;
            let size = bytes.len() as u64;
            let (d, pr, kind, name) = (dest.clone(), progress.clone(), f.kind, stem(&f.name).to_string());
            on(samplers, dest, move |s| {
                store(&d, s, kind, &name, &bytes, &pr).map(drop)
            })
            .await
            .map_err(|e| format!("{}: {e}", f.rel()))?;
            progress.end(size);
        }
        existing.insert(item);
        result.done.push(f.rel());
    }
    Ok(result)
}
