//! Wwise container indexing and one-pass extraction. Offsets are relative to the decoded bank.
mod cache;
mod duration;
pub mod tool;
pub use cache::{Preview, cache_bytes};
#[cfg(test)]
mod tests;

use crate::{
    Archive, ExportProgress, ExportReport, NodeId,
    output::{Outputs, check, copy_range},
};
use std::{
    fs::File,
    io::{self, Cursor, Read, Seek, SeekFrom},
    path::{Path, PathBuf},
    sync::{Arc, Mutex, mpsc},
    thread,
};
use tempfile::NamedTempFile;

#[derive(Debug)]
pub struct Entry {
    pub id: u32,
    pub offset: u64,
    pub size: u64,
    pub language_id: Option<u32>,
}
pub struct Bank {
    archive: Arc<Archive>,
    node: NodeId,
    pak: PathBuf,
    base: Option<u64>,
    hash: u64,
    pub entries: Vec<Entry>,
    decoded_durations: Option<Vec<Option<f64>>>,
}
impl Archive {
    pub fn is_sound_bank(&self, id: NodeId) -> bool {
        self.tree().node(id).is_some_and(|n| {
            !n.is_dir()
                && matches!(
                    crate::file_kind(&n.name).to_ascii_lowercase().as_str(),
                    "bnk" | "sbnk" | "pck" | "spck"
                )
        })
    }
}

struct Stream<'a> {
    raw: Option<(File, u64)>,
    decoded: Option<Box<dyn Read + 'a>>,
    pos: u64,
    buf: Vec<u8>,
    #[cfg(test)]
    read: u64,
}
impl Read for Stream<'_> {
    fn read(&mut self, dst: &mut [u8]) -> io::Result<usize> {
        let n = match &mut self.raw {
            Some((file, _)) => file.read(dst)?,
            None => self.decoded.as_mut().unwrap().read(dst)?,
        };
        self.pos += n as u64;
        #[cfg(test)]
        {
            self.read += n as u64;
        }
        Ok(n)
    }
}
impl Stream<'_> {
    fn at(&mut self, offset: u64, p: &ExportProgress) -> io::Result<()> {
        check(p)?;
        if offset == self.pos {
            return Ok(());
        }
        if let Some((file, base)) = &mut self.raw {
            file.seek(SeekFrom::Start(*base + offset))?;
        } else {
            let gap = offset
                .checked_sub(self.pos)
                .ok_or_else(|| io::Error::other("Overlapping audio entries"))?;
            copy_range(self.decoded.as_mut().unwrap(), io::sink(), gap, &mut self.buf, p, false)?;
            #[cfg(test)]
            {
                self.read += gap;
            }
        }
        self.pos = offset;
        Ok(())
    }
    fn extract(&mut self, e: &Entry, dir: &Path, p: &ExportProgress) -> io::Result<NamedTempFile> {
        let mut temp = tempfile::Builder::new().suffix(".wem").tempfile_in(dir)?;
        self.at(e.offset, p)?;
        let mut buf = std::mem::take(&mut self.buf);
        let result = copy_range(&mut *self, &mut temp, e.size, &mut buf, p, false);
        self.buf = buf;
        result?;
        Ok(temp)
    }
}
fn u32_at(data: &[u8], pos: usize) -> io::Result<u32> {
    Ok(u32::from_le_bytes(
        data.get(pos..pos + 4)
            .ok_or_else(|| io::Error::other("Short audio header"))?
            .try_into()
            .unwrap(),
    ))
}
const MAX_INDEX: u64 = 64 << 20;
fn index(stream: &mut Stream<'_>, len: u64, p: &ExportProgress) -> io::Result<Vec<Entry>> {
    let mut header = [0; 8];
    let mut didx = None;
    let mut bank_header = false;
    while stream.pos + 8 <= len {
        check(p)?;
        stream.read_exact(&mut header)?;
        let size = u32_at(&header, 4)? as u64;
        let end = stream.pos + size;
        if end > len {
            return Err(io::Error::other("Section extends beyond bank"));
        }
        match &header[..4] {
            b"AKPK" if stream.pos == 8 => {
                if !(36..=MAX_INDEX).contains(&end) {
                    return Err(io::Error::other("Invalid PCK header size"));
                }
                let mut bytes = header.to_vec();
                bytes.resize(end as usize, 0);
                stream.read_exact(&mut bytes[8..])?;
                // PckHeader allocates tables by their embedded counts. Check them against the bounded header first.
                let lang = u32_at(&bytes, 12)? as usize;
                let bnk = u32_at(&bytes, 16)? as usize;
                let wem = u32_at(&bytes, 20)? as usize;
                let unknown = u32_at(&bytes, 24)? as usize;
                if 28 + lang + bnk + wem + unknown > bytes.len()
                    || 4 + 8 * u32_at(&bytes, 28)? as usize > lang
                    || 4 + 20 * u32_at(&bytes, 28 + lang + bnk)? as usize > wem
                {
                    return Err(io::Error::other("Invalid PCK table size"));
                }
                let h = re_sound::pck::PckHeader::from_reader(&mut Cursor::new(bytes)).map_err(io::Error::other)?;
                return h
                    .wem_entries
                    .into_iter()
                    .map(|e| {
                        let offset = e.offset as u64;
                        if offset < end || offset + e.length as u64 > len {
                            return Err(io::Error::other("PCK media missing or truncated"));
                        }
                        Ok(Entry {
                            id: e.id,
                            offset,
                            size: e.length as u64,
                            language_id: Some(e.language_id),
                        })
                    })
                    .collect();
            }
            b"BKHD" if stream.pos == 8 => {
                bank_header = true;
                stream.at(end, p)?;
            }
            b"DIDX" => {
                if size > MAX_INDEX || size % 12 != 0 {
                    return Err(io::Error::other("Invalid DIDX size"));
                }
                let mut data = vec![0; size as usize];
                stream.read_exact(&mut data)?;
                didx = Some(data);
            }
            b"DATA" => {
                let data = didx.ok_or_else(|| io::Error::other("Missing DIDX"))?;
                return data
                    .chunks_exact(12)
                    .map(|row| {
                        let offset = stream.pos + u32_at(row, 4)? as u64;
                        let size = u32_at(row, 8)? as u64;
                        if offset + size > end {
                            return Err(io::Error::other("WEM outside DATA"));
                        }
                        Ok(Entry {
                            id: u32_at(row, 0)?,
                            offset,
                            size,
                            language_id: None,
                        })
                    })
                    .collect();
            }
            _ => stream.at(end, p)?,
        }
    }
    if bank_header && didx.is_none() && stream.pos == len {
        return Ok(vec![]);
    }
    Err(io::Error::other("Missing audio data"))
}
impl Bank {
    pub fn open(archive: Arc<Archive>, node: NodeId, p: &ExportProgress) -> io::Result<Self> {
        check(p)?;
        if !archive.is_sound_bank(node) {
            return Err(io::Error::other("Expected a sound bank"));
        }
        let slot = archive.tree().get(node).slot().unwrap();
        let pak = &archive.paks()[slot.pak as usize];
        let entry = &pak.entries()[slot.entry as usize];
        let len = crate::archive::payload_size(entry);
        let base = Archive::direct_offset(entry);
        let mut bank = Self {
            node,
            pak: pak.path.clone(),
            hash: entry.hash(),
            base,
            entries: vec![],
            decoded_durations: None,
            archive,
        };
        let mut stream = bank.stream()?;
        let entries = index(&mut stream, len, p)?;
        // Compressed banks are forward-only. Walk them once on the open worker.
        let decoded = if base.is_none() {
            let mut order: Vec<_> = (0..entries.len()).collect();
            order.sort_unstable_by_key(|&i| entries[i].offset);
            let mut times = vec![None; entries.len()];
            for i in order {
                check(p)?;
                times[i] = duration::read(&mut stream, &entries[i], p);
            }
            Some(times)
        } else {
            None
        };
        drop(stream);
        bank.decoded_durations = decoded;
        bank.entries = entries;
        Ok(bank)
    }
    /// Direct banks need only one file handle per visible page.
    pub fn durations(&self, indices: &[u32]) -> Vec<Option<f64>> {
        let mut stream = self.base.and_then(|_| self.stream().ok());
        let progress = ExportProgress::default();
        indices.iter().map(|&i| {
            let entry = self.entries.get(i as usize)?;
            match &self.decoded_durations {
                Some(times) => times[i as usize],
                None => duration::read(stream.as_mut()?, entry, &progress),
            }
        }).collect()
    }

    fn stream(&self) -> io::Result<Stream<'_>> {
        let mut stream = Stream {
            raw: None,
            decoded: None,
            pos: 0,
            buf: vec![0; 128 << 10],
            #[cfg(test)]
            read: 0,
        };
        if let Some(base) = self.base {
            let mut f = File::open(&self.pak)?;
            f.seek(SeekFrom::Start(base))?;
            stream.raw = Some((f, base));
        } else {
            stream.decoded = Some(Box::new(self.archive.reader(self.node).map_err(io::Error::other)?))
        }
        Ok(stream)
    }
    /// Names keep language variants distinct even when the media ID is identical.
    pub fn export(
        self: Arc<Self>,
        mut ids: Vec<u32>,
        dest: &Path,
        cli: Option<PathBuf>,
    ) -> io::Result<(Outputs, AudioExport)> {
        if ids.iter().any(|&id| id as usize >= self.entries.len()) {
            return Err(io::Error::other("Invalid media index"));
        }
        ids.sort_unstable_by_key(|&i| (self.entries[i as usize].offset, i));
        ids.dedup();
        let work = AudioExport { bank: self, ids, cli };
        let outputs = Outputs::new(dest, work.names(), &[&work.bank.pak])?;
        Ok((outputs, work))
    }
}

pub struct AudioExport {
    bank: Arc<Bank>,
    ids: Vec<u32>,
    cli: Option<PathBuf>,
}

impl AudioExport {
    fn names(&self) -> impl Iterator<Item = (String, u64)> + '_ {
        let ext = if self.cli.is_some() { "wav" } else { "wem" };
        self.ids.iter().map(move |&i| {
            let e = &self.bank.entries[i as usize];
            (format!("{:016X}-{i}-{}.{ext}", self.bank.hash, e.id), e.size)
        })
    }

    /// Index every selected bank before the single conflict scan. No directories are created until run.
    pub fn batch(
        archive: Arc<Archive>,
        nodes: Vec<NodeId>,
        dest: &Path,
        cli: Option<PathBuf>,
        p: &ExportProgress,
    ) -> io::Result<(Outputs, Vec<Self>)> {
        let mut jobs = Vec::new();
        let mut names = Vec::new();
        for node in nodes {
            check(p)?;
            let bank = Arc::new(
                Bank::open(archive.clone(), node, p)
                    .map_err(|e| io::Error::other(format!("{}: {e}", archive.path(node))))?,
            );
            if bank.entries.is_empty() {
                continue;
            }
            let mut ids: Vec<_> = (0..bank.entries.len() as u32).collect();
            ids.sort_unstable_by_key(|&i| (bank.entries[i as usize].offset, i));
            let folder = format!("{}-{:016X}", archive.tree().get(node).name, bank.hash);
            let folder = crate::export::paths::component(node, &folder);
            let directory = dest.join(folder.as_ref());
            if directory.try_exists()?
                && (!directory.is_dir() || directory.symlink_metadata()?.file_type().is_symlink())
            {
                return Err(io::Error::other(format!("Invalid output folder: {folder}")));
            }
            let job = Self {
                bank,
                ids,
                cli: cli.clone(),
            };
            for (name, size) in job.names() {
                check(p)?;
                names.push((format!("{folder}/{name}"), size));
            }
            jobs.push(job);
        }
        let inputs: std::collections::HashSet<&Path> = jobs.iter().map(|j| j.bank.pak.as_path()).collect();
        let out = Outputs::new(dest, names, &inputs.into_iter().collect::<Vec<_>>())?;
        Ok((out, jobs))
    }

    pub fn run_batch(jobs: &[Self], out: &Outputs, p: &ExportProgress, report: &mut ExportReport) {
        let mut rest = &out.files[..];
        for job in jobs {
            if p.is_cancelled() {
                break;
            }
            let (files, next) = rest.split_at(job.ids.len());
            rest = next;
            if files.iter().all(|f| f.skip) {
                continue;
            }
            let dir = files[0].path.parent().unwrap();
            if let Err(e) = std::fs::create_dir_all(dir) {
                for f in files.iter().filter(|f| !f.skip) {
                    f.record(Err(io::Error::other(e.to_string())), p, report);
                }
                continue;
            }
            job.write(files, dir, p, report);
        }
    }

    pub fn run(&self, out: &Outputs, p: &ExportProgress, report: &mut ExportReport) {
        self.write(&out.files, &out.dest, p, report)
    }
    fn write(&self, files: &[crate::output::Target], dir: &Path, p: &ExportProgress, report: &mut ExportReport) {
        let mut stream = self.bank.stream();
        let report = Mutex::new(report);
        let record = |i: usize, result: io::Result<u64>| {
            let target = &files[i];
            if result.is_ok() {
                p.bytes_done
                    .fetch_add(target.size, std::sync::atomic::Ordering::Relaxed);
            }
            target.record(result, p, &mut report.lock().unwrap());
        };
        let (tx, rx) = mpsc::sync_channel::<(usize, NamedTempFile)>(2);
        let receiver = Mutex::new(rx);
        thread::scope(|scope| {
            let rx = &receiver;
            if let Some(cli) = &self.cli {
                let workers = thread::available_parallelism()
                    .map_or(1, usize::from)
                    .min(8)
                    .min(self.ids.len());
                for _ in 0..workers {
                    let record = &record;
                    scope.spawn(move || {
                        loop {
                            let Ok((i, wem)) = rx.lock().unwrap().recv() else { break };
                            if p.is_cancelled() {
                                continue;
                            }
                            let target = &files[i];
                            let result = tool::decode(cli, wem.path(), dir, p).and_then(|wav| target.publish(wav, p));
                            record(i, result);
                        }
                    });
                }
            }
            for (i, &id) in self.ids.iter().enumerate() {
                let target = &files[i];
                if target.skip {
                    continue;
                }
                if p.is_cancelled() {
                    break;
                }
                let temp = stream
                    .as_mut()
                    .map_err(|e| io::Error::other(e.to_string()))
                    .and_then(|s| s.extract(&self.bank.entries[id as usize], dir, p));
                match temp {
                    Ok(wem) if self.cli.is_some() => {
                        if tx.send((i, wem)).is_err() {
                            break;
                        }
                    }
                    other => record(i, other.and_then(|wem| target.publish(wem, p))),
                }
            }
            drop(tx);
        });
    }
}
