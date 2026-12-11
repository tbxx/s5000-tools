//! A simulated S5000 that answers like the real one: memory with samples,
//! programs and multis, transfers, the screen and meters. Used for tests and
//! to develop or demonstrate the tools without hardware.

use std::collections::VecDeque;
use std::io;
use std::time::Duration;

use s5k_formats::{Multi, Program, Wav};
use s5k_protocol::encode::{self, read_u14, split7};
use s5k_protocol::panel::SCREEN_BYTES;
use s5k_protocol::sysex::{self, section};
use s5k_protocol::{Message, Transport};

use crate::sim_disk::{DiskState, Folder, SimDisk};

#[derive(Debug)]
enum Mode {
    Idle,
    /// Sending a file to the host in blocks; waiting for the host's `00`.
    Download {
        data: Vec<u8>,
        sent: usize,
    },
    /// Receiving a file: requested `want` bytes at `offset`.
    Upload {
        kind: u8,
        name: String,
        file: Vec<u8>,
        offset: usize,
        want: usize,
        got: usize,
    },
}

/// The simulated sampler. Implements [`Transport`], so a [`crate::Sampler`]
/// can be connected to it directly.
#[derive(Debug)]
pub struct Simulator {
    pub samples: Vec<(String, Vec<u8>)>,
    pub programs: Vec<(String, Vec<u8>)>,
    pub multis: Vec<(String, Vec<u8>)>,
    current: [usize; 3],
    pub(crate) out: VecDeque<Vec<u8>>,
    pending: Vec<u8>,
    mode: Mode,
    upload_size: usize,
    /// Disks and the selected disk/folder.
    pub disk: DiskState,
    /// Every SysEx message received, for tests.
    pub log: Vec<Message>,
    /// Heartbeat messages on (`00 07 01`): keep-alives then flag memory
    /// changes, as the sampler does.
    heartbeat: bool,
    /// Memory as of the last keep-alive, to tell whether it changed.
    seen: Option<Vec<String>>,
    /// Play mode (`02 20`): 0 Multi.
    play_mode: u8,
    /// The multi being played, by name. Selecting another multi over SysEx
    /// does not change it; setting Multi play mode plays the current one.
    playing: Option<String>,
    /// Notes held over USB MIDI: (channel, note).
    held: Vec<(u8, u8)>,
}

const BLOCK: usize = 16384;

/// A short stereo WAV of silence.
pub fn demo_wav(frames: usize) -> Vec<u8> {
    let mut fmt = Vec::new();
    for v in [1u16, 2] {
        fmt.extend_from_slice(&v.to_le_bytes());
    }
    fmt.extend_from_slice(&44100u32.to_le_bytes());
    fmt.extend_from_slice(&(44100u32 * 4).to_le_bytes());
    fmt.extend_from_slice(&4u16.to_le_bytes());
    fmt.extend_from_slice(&16u16.to_le_bytes());
    let mut body = Vec::new();
    for (id, data) in [(b"fmt ", fmt), (b"data", vec![0u8; frames * 4])] {
        body.extend_from_slice(id);
        body.extend_from_slice(&(data.len() as u32).to_le_bytes());
        body.extend_from_slice(&data);
    }
    let mut out = b"RIFF".to_vec();
    out.extend_from_slice(&(body.len() as u32 + 4).to_le_bytes());
    out.extend_from_slice(b"WAVE");
    out.extend_from_slice(&body);
    out
}

impl Default for Simulator {
    fn default() -> Self {
        Self::empty()
    }
}

impl Simulator {
    pub fn empty() -> Self {
        Self {
            samples: Vec::new(),
            programs: Vec::new(),
            multis: Vec::new(),
            current: [0; 3],
            out: VecDeque::new(),
            pending: Vec::new(),
            mode: Mode::Idle,
            upload_size: 0,
            disk: DiskState::default(),
            log: Vec::new(),
            heartbeat: false,
            seen: None,
            play_mode: 0,
            playing: None,
            held: Vec::new(),
        }
    }

    /// A sampler with a few made-up items in memory.
    pub fn demo() -> Self {
        let mut sim = Self::empty();
        sim.samples.push(("Kick".into(), demo_wav(11025)));
        sim.samples.push(("Snare".into(), demo_wav(8000)));
        sim.samples.push(("Pad C3".into(), demo_wav(88200)));
        let mut drums = Program::blank(2);
        drums.keygroup_mut(0).unwrap().set_zone_sample(0, "Kick").unwrap();
        drums
            .keygroup_mut(1)
            .unwrap()
            .set_zone_sample(0, "Snare")
            .unwrap();
        sim.programs.push(("Drums".into(), drums.to_bytes()));
        let mut pad = Program::blank(1);
        pad.keygroup_mut(0).unwrap().set_zone_sample(0, "Pad C3").unwrap();
        sim.programs.push(("Pad".into(), pad.to_bytes()));
        let mut multi = Multi::blank(32);
        multi.set_part_program(0, "Drums").unwrap();
        multi.set_part_program(1, "Pad").unwrap();
        sim.multis.push(("Song".into(), multi.to_bytes()));
        sim.playing = Some("Song".into());

        // A disk holding copies of these and a little more.
        let file = |name: &str, bytes: &[u8]| (name.to_string(), bytes.to_vec());
        let drums = Folder {
            folders: Vec::new(),
            files: vec![
                file("Drums.akp", &sim.programs[0].1),
                file("Kick.wav", &sim.samples[0].1),
                file("Snare.wav", &sim.samples[1].1),
            ],
        };
        let mut lead = Program::blank(1);
        lead.keygroup_mut(0)
            .unwrap()
            .set_zone_sample(0, "Lead A3")
            .unwrap();
        let synths = Folder {
            folders: Vec::new(),
            files: vec![
                file("Lead.akp", &lead.to_bytes()),
                file("Lead A3.wav", &demo_wav(44100)),
                file("Pad.akp", &sim.programs[1].1),
                file("Pad C3.wav", &sim.samples[2].1),
            ],
        };
        let root = Folder {
            folders: vec![
                ("DRUMS".into(), drums),
                ("SYNTHS".into(), synths),
                ("EMPTY".into(), Folder::default()),
            ],
            files: vec![file("Song.akm", &sim.multis[0].1)],
        };
        sim.disk.disks.push(SimDisk {
            handle: 5,
            name: "SIM DISK".into(),
            root,
            capacity: 512 << 20,
        });
        sim
    }

    pub(crate) fn items(&self, kind: usize) -> &Vec<(String, Vec<u8>)> {
        match kind {
            0 => &self.samples,
            1 => &self.programs,
            _ => &self.multis,
        }
    }

    /// Puts an item into memory, replacing one with the same name.
    pub(crate) fn store(&mut self, kind: usize, name: &str, bytes: Vec<u8>) {
        let list = self.list(kind);
        match list.iter().position(|e| e.0 == name) {
            Some(i) => list[i].1 = bytes,
            None => list.push((name.to_string(), bytes)),
        }
    }

    fn list(&mut self, kind: usize) -> &mut Vec<(String, Vec<u8>)> {
        match kind {
            0 => &mut self.samples,
            1 => &mut self.programs,
            _ => &mut self.multis,
        }
    }

    pub(crate) fn reply(&mut self, msg: &Message, status: u8, data: &[u8]) {
        let mut out = vec![
            0xF0,
            sysex::AKAI,
            sysex::MODEL,
            sysex::DEVICE,
            0,
            0,
            status,
            msg.section,
        ];
        out.push(msg.reply_item());
        out.extend_from_slice(data);
        out.push(0xF7);
        // The real sampler sends long replies in 64-byte packets.
        for chunk in out.chunks(64) {
            self.out.push_back(chunk.to_vec());
        }
    }

    pub(crate) fn done(&mut self, msg: &Message) {
        self.reply(msg, 0x44, &[]);
    }

    pub(crate) fn error(&mut self, msg: &Message, code: u16) {
        self.reply(msg, 0x45, &encode::u14(code));
    }

    /// Whether memory changed since the last keep-alive (with heartbeat on).
    fn memory_changed(&mut self) -> bool {
        let now: Vec<String> = [&self.samples, &self.programs, &self.multis]
            .iter()
            .flat_map(|list| list.iter().map(|(name, _)| name.clone()).chain([String::new()]))
            .collect();
        let before = self.seen.replace(now);
        self.heartbeat && before.is_some_and(|b| Some(b) != self.seen)
    }

    fn names(&self, kind: usize) -> Vec<u8> {
        let list = match kind {
            0 => &self.samples,
            1 => &self.programs,
            _ => &self.multis,
        };
        list.iter().flat_map(|(n, _)| encode::string(n)).collect()
    }

    fn handle(&mut self, msg: Message) {
        self.log.push(msg.clone());
        let d = msg.data.clone();
        let indexed = sysex::is_indexed(msg.section);
        let (index, rest) = if indexed {
            (read_u14(&[msg.item, d[0]]).unwrap_or(0) as usize, &d[1..])
        } else {
            (0, &d[..])
        };
        let item = if indexed {
            rest.first().copied().unwrap_or(0)
        } else {
            msg.item
        };
        let args = if indexed { &rest[1.min(rest.len())..] } else { rest };
        let kind_of = |s: u8| match s {
            section::SAMPLE | section::SAMPLE_BY_INDEX => Some(0),
            section::PROGRAM | section::PROGRAM_BY_INDEX => Some(1),
            section::MULTI | section::MULTI_BY_INDEX => Some(2),
            _ => None,
        };
        let count = |sim: &Self, k: usize| match k {
            0 => sim.samples.len(),
            1 => sim.programs.len(),
            _ => sim.multis.len(),
        };

        match (msg.section, item) {
            (section::SYSEX_CONFIG, 0x07) => {
                self.heartbeat = args.first() == Some(&1);
                self.done(&msg)
            }
            (section::SYSEX_CONFIG, 0x06) => {
                let mut echo = args.to_vec();
                echo.resize(4, 0);
                self.reply(&msg, 0x52, &echo)
            }
            (section::SYSEX_CONFIG, _) => self.done(&msg),
            (section::SYSTEM, 0x03) => self.reply(&msg, 0x52, &encode::string("AKAI S5000 (simulated)")),
            (section::SYSTEM, 0x00) => self.reply(&msg, 0x52, &[2, 14]),
            (section::SYSTEM, 0x30 | 0x31) => self.reply(&msg, 0x52, &[99]),
            (section::SYSTEM, 0x20) => self.reply(&msg, 0x52, &[self.play_mode]),
            (section::SYSTEM, 0x10) => {
                self.play_mode = args.first().copied().unwrap_or(0).min(3);
                if self.play_mode == 0 {
                    self.playing = self.multis.get(self.current[2]).map(|(n, _)| n.clone());
                }
                self.done(&msg)
            }
            (section::MULTI, 0x43) => match self.multis.get(self.current[2]) {
                Some((name, _)) => {
                    let name = encode::string(name);
                    self.reply(&msg, 0x52, &name)
                }
                None => self.error(&msg, 4),
            },
            (section::SYSTEM, 0x32) => {
                self.samples.clear();
                self.programs.clear();
                self.multis.clear();
                self.done(&msg)
            }
            (section::SAMPLE, 0x10) | (section::PROGRAM, 0x10) | (section::MULTI, 0x40) => {
                let k = kind_of(msg.section).unwrap();
                let n = count(self, k) as u16;
                self.reply(&msg, 0x52, &encode::u14(n))
            }
            (section::SAMPLE, 0x12) | (section::PROGRAM, 0x19) | (section::MULTI, 0x51) => {
                let k = kind_of(msg.section).unwrap();
                if count(self, k) == 0 {
                    return self.error(&msg, 4);
                }
                let names = self.names(k);
                self.reply(&msg, 0x52, &names)
            }
            (s, 0x06) if kind_of(s).is_some() && !indexed => {
                let k = kind_of(s).unwrap();
                let i = read_u14(args).unwrap_or(0) as usize;
                if i >= count(self, k) {
                    return self.error(&msg, 4);
                }
                self.current[k] = i;
                self.done(&msg)
            }
            (s, 0x08) if kind_of(s).is_some() && !indexed => {
                let k = kind_of(s).unwrap();
                let i = self.current[k];
                if i >= count(self, k) {
                    return self.error(&msg, 6);
                }
                self.list(k).remove(i);
                self.done(&msg)
            }
            (section::SAMPLE | section::PROGRAM, 0x09) | (section::MULTI, 0x30) => {
                let k = kind_of(msg.section).unwrap();
                let i = self.current[k];
                let name = encode::read_string(args).0;
                let Some(entry) = self.list(k).get_mut(i) else {
                    return self.error(&msg, 4);
                };
                let old = std::mem::replace(&mut entry.0, name.clone());
                if k == 2 && self.playing.as_ref() == Some(&old) {
                    self.playing = Some(name);
                }
                self.done(&msg)
            }
            (section::PROGRAM, 0x03) => {
                let kgs = args.first().copied().unwrap_or(1) as usize;
                let name = encode::read_string(&args[1.min(args.len())..]).0;
                self.programs.push((name, Program::blank(kgs).to_bytes()));
                self.current[1] = self.programs.len() - 1;
                self.done(&msg)
            }
            (section::MULTI, 0x01) => {
                let parts = [32, 64, 128][args.first().copied().unwrap_or(0).min(2) as usize];
                let n = self.multis.len() + 1;
                self.multis
                    .push((format!("New Multi  {n}"), Multi::blank(parts).to_bytes()));
                self.current[2] = self.multis.len() - 1;
                self.done(&msg)
            }
            (section::MULTI, 0x02) => {
                let name = encode::read_string(args).0;
                let i = self.current[2];
                if let Some(entry) = self.multis.get_mut(i) {
                    entry.0 = name;
                }
                self.done(&msg)
            }
            (section::SAMPLE_BY_INDEX, 0x34) => match self.samples.get(index) {
                Some((_, bytes)) => {
                    let (channels, frames, rate) = Wav::parse(bytes)
                        .map(|w| (w.format().channels, w.frames(), w.format().sample_rate))
                        .unwrap_or((0, 0, 0));
                    let mut data = vec![0, channels as u8]; // RAM sample
                    data.extend(split7(frames as u64, 4));
                    data.extend(split7(rate as u64, 4));
                    self.reply(&msg, 0x52, &data)
                }
                None => self.error(&msg, 4),
            },
            (section::SAMPLE_BY_INDEX, 0x0A | 0x0B) => {
                if index < self.samples.len() {
                    self.done(&msg)
                } else {
                    self.error(&msg, 4)
                }
            }
            (section::PROGRAM_BY_INDEX, 0x14) => match self.programs.get(index) {
                Some((_, bytes)) => {
                    let n = Program::parse(bytes).map(|p| p.keygroups().count()).unwrap_or(0);
                    self.reply(&msg, 0x52, &[n as u8])
                }
                None => self.error(&msg, 4),
            },
            (section::MULTI_BY_INDEX, 0x44) => match self.multis.get(index) {
                Some((_, bytes)) => {
                    let n = Multi::parse(bytes).map(|m| m.part_count()).unwrap_or(32);
                    self.reply(&msg, 0x52, &[(n - 1) as u8])
                }
                None => self.error(&msg, 4),
            },
            (section::MULTI_BY_INDEX, 0x45) => {
                let part = args.first().copied().unwrap_or(0) as usize;
                let name = self
                    .multis
                    .get(index)
                    .and_then(|(_, b)| Multi::parse(b).ok())
                    .and_then(|m| m.part_program(part))
                    .unwrap_or_default();
                self.reply(&msg, 0x52, &encode::string(&name))
            }
            (s, 0x05) if kind_of(s).is_some() && !indexed => {
                let k = kind_of(s).unwrap();
                let name = encode::read_string(args).0;
                match self.items(k).iter().position(|(n, _)| *n == name) {
                    Some(i) => {
                        self.current[k] = i;
                        self.done(&msg)
                    }
                    None => self.error(&msg, 4),
                }
            }
            (section::SAMPLE, 0x13) | (section::PROGRAM, 0x12) | (section::MULTI, 0x42) => {
                let k = kind_of(msg.section).unwrap();
                if self.current[k] >= count(self, k) {
                    return self.error(&msg, 4);
                }
                let i = self.current[k] as u16;
                self.reply(&msg, 0x52, &encode::u14(i))
            }
            (section::SAMPLE, 0x11) => {
                let i = read_u14(args).unwrap_or(0) as usize;
                match self.samples.get(i) {
                    Some((name, _)) => {
                        let name = encode::string(name);
                        self.reply(&msg, 0x52, &name)
                    }
                    None => self.error(&msg, 4),
                }
            }
            (section::PROGRAM, 0x18) | (section::MULTI, 0x50) | (section::MULTI, 0x52) => {
                let k = kind_of(msg.section).unwrap();
                if count(self, k) == 0 {
                    return self.error(&msg, 4);
                }
                let data: Vec<u8> = if item == 0x52 {
                    self.multis
                        .iter()
                        .map(|(_, b)| Multi::parse(b).map_or(31, |m| m.part_count() as u8 - 1))
                        .collect()
                } else {
                    vec![0; 2 * count(self, k)] // numbers off
                };
                self.reply(&msg, 0x52, &data)
            }
            (section::PROGRAM, 0x02) => {
                let name = encode::read_string(args).0;
                self.programs.push((name, Program::blank(1).to_bytes()));
                self.current[1] = self.programs.len() - 1;
                self.done(&msg)
            }
            (section::PROGRAM_BY_INDEX, 0x0B | 0x0C) => {
                let n = args.first().copied().unwrap_or(0) as usize;
                let Some(mut p) = self.programs.get(index).and_then(|(_, b)| Program::parse(b).ok()) else {
                    return self.error(&msg, 4);
                };
                let ok = if item == 0x0B {
                    p.add_keygroups(n);
                    true
                } else {
                    p.keygroups().count() > 1 && p.remove_keygroup(n)
                };
                if !ok {
                    return self.error(&msg, 6);
                }
                self.programs[index].1 = p.to_bytes();
                self.done(&msg)
            }
            (section::MULTI_BY_INDEX, 0x46 | 0x47 | 0x48 | 0x34) => {
                let Some(mut m) = self.multis.get(index).and_then(|(_, b)| Multi::parse(b).ok()) else {
                    return self.error(&msg, 4);
                };
                let part = args.first().copied().unwrap_or(0) as usize;
                match item {
                    0x46 => {
                        let names: Vec<u8> = (0..m.part_count())
                            .flat_map(|p| encode::string(&m.part_program(p).unwrap_or_default()))
                            .collect();
                        self.reply(&msg, 0x52, &names)
                    }
                    0x47 => {
                        if part >= m.part_count() {
                            return self.error(&msg, 2);
                        }
                        let v = |name: &str| m.part_get(part, name).unwrap_or(0);
                        let data = [
                            v("midi_channel") as u8,
                            0,
                            0,
                            v("level") as u8,
                            0,
                            (v("pan") + 64) as u8,
                            v("fx_channel") as u8,
                            v("fx_send") as u8,
                            (v("fine") + 50) as u8,
                            (v("semitone") + 36) as u8,
                            v("low_key") as u8,
                            v("high_key") as u8,
                        ];
                        self.reply(&msg, 0x52, &data)
                    }
                    0x48 => {
                        let states = vec![0; m.part_count()];
                        self.reply(&msg, 0x52, &states)
                    }
                    _ => {
                        if m.set_part_program(part, "").is_err() {
                            return self.error(&msg, 2);
                        }
                        self.multis[index].1 = m.to_bytes();
                        self.done(&msg)
                    }
                }
            }
            (section::SAMPLE_BY_INDEX, 0x4B) => {
                let Some(wav) = self.samples.get(index).and_then(|(_, b)| Wav::parse(b).ok()) else {
                    return self.error(&msg, 4);
                };
                let info = wav.akai_info();
                let end = info.map_or(wav.frames().saturating_sub(1), |i| i.play_end);
                let mut data = split7(info.map_or(0, |i| i.play_start) as u64, 4);
                data.extend(split7(end as u64, 4));
                data.push(info.map_or(60, |i| i.root_note));
                data.extend(encode::signed7(info.map_or(0, |i| i.semitone as i32)));
                data.extend(encode::signed7(info.map_or(0, |i| i.fine as i32)));
                data.push(0);
                let (ls, le) = info
                    .and_then(|i| i.loop_points)
                    .unwrap_or((0x0FFF_FFFF, 0x0FFF_FFFF));
                data.extend(split7(ls as u64, 4));
                data.extend(split7(le as u64, 4));
                self.reply(&msg, 0x52, &data)
            }
            (section::SCENELIST, 0x10) | (section::SONG, 0x10 | 0x20) => self.reply(&msg, 0x52, &[0, 0]),
            (section::PANEL, _) => self.done(&msg),
            (section::DISK, item) => {
                let args = args.to_vec();
                self.handle_disk(&msg, item, &args)
            }
            _ => self.error(&msg, 0),
        }
    }

    fn handle_raw(&mut self, p: &[u8]) {
        if let Mode::Download { data, sent } = &mut self.mode
            && p == [0]
        {
            let (data, sent) = (std::mem::take(data), *sent);
            self.next_block(data, sent);
            return;
        }
        if let Mode::Upload { file, want, got, .. } = &mut self.mode {
            if *got < *want {
                file.extend_from_slice(p);
                *got += p.len();
                return;
            }
            if p == [0] {
                self.next_request();
                return;
            }
        }
        match p.first() {
            Some(0x03 | 0x04) => {}
            Some(0x30) => {
                let changed = self.memory_changed();
                let block = self.heartbeat && !self.multis.is_empty();
                self.out
                    .push_back(vec![block as u8, 0, 0, if changed { 2 } else { 0 }]);
                if block {
                    let voices = self.part_voices();
                    self.out.push_back(voices.to_vec());
                }
            }
            Some(0x01) => {
                let screen = vec![0u8; SCREEN_BYTES];
                for chunk in screen.chunks(4096) {
                    self.out.push_back(chunk.to_vec());
                }
                self.out.push_back(vec![0x10]);
            }
            Some(0x50) => {
                let mut m = vec![0x60u8; 32];
                m[..3].copy_from_slice(&[0x50, 0x40, 0x83]);
                self.out.push_back(m);
            }
            Some(&cmd @ (0x21 | 0x23 | 0x25)) if p.len() == 3 => {
                let k = match cmd {
                    0x21 => 0,
                    0x23 => 1,
                    _ => 2,
                };
                let i = p.get(1..3).map_or(0, |b| u16::from_be_bytes([b[0], b[1]])) as usize;
                let data = self.list(k).get(i).map(|e| e.1.clone()).unwrap_or_default();
                self.next_block(data, 0);
            }
            Some(0x41) => {
                let i = p.get(1..3).map_or(0, |b| u16::from_be_bytes([b[0], b[1]])) as usize;
                let data = self.disk_file(i);
                self.next_block(data, 0);
            }
            Some(&cmd @ (0x20 | 0x22 | 0x24 | 0x40)) if p.len() > 5 => {
                let size = u32::from_be_bytes(p[1..5].try_into().unwrap()) as usize;
                let name = encode::read_string(&p[5..]).0;
                self.mode = Mode::Upload {
                    kind: cmd,
                    name,
                    file: Vec::with_capacity(size),
                    offset: 0,
                    want: 0,
                    got: 0,
                };
                self.next_request_with_size(size);
            }
            _ => {}
        }
    }

    /// The keep-alive's 128 bytes: voices per part of the playing multi, one
    /// per held note on the part's channel and within its key range.
    fn part_voices(&self) -> [u8; 128] {
        let mut voices = [0u8; 128];
        let multi = (self.play_mode == 0)
            .then_some(self.playing.as_ref())
            .flatten()
            .and_then(|name| self.multis.iter().find(|(n, _)| n == name))
            .and_then(|(_, b)| Multi::parse(b).ok());
        let Some(m) = multi else { return voices };
        for (part, v) in voices.iter_mut().enumerate().take(m.part_count()) {
            if m.part_program(part).is_none() {
                continue;
            }
            let get = |f: &str| m.part_get(part, f).unwrap_or(0);
            let (ch, low, high) = (get("midi_channel"), get("low_key"), get("high_key"));
            let n = self
                .held
                .iter()
                .filter(|&&(c, k)| i32::from(c) == ch && (low..=high).contains(&i32::from(k)))
                .count();
            *v = n.min(127) as u8;
        }
        voices
    }

    /// Follows notes played over USB MIDI, for the voice counts.
    fn play(&mut self, msg: &[u8]) {
        let (status, ch) = (msg[0] & 0xF0, msg[0] & 0x0F);
        match (status, msg.get(1).copied(), msg.get(2).copied()) {
            (0x90, Some(k), Some(vel)) if vel > 0 => {
                if !self.held.contains(&(ch, k)) {
                    self.held.push((ch, k));
                }
            }
            (0x80 | 0x90, Some(k), _) => self.held.retain(|&h| h != (ch, k)),
            // All sound off, all notes off.
            (0xB0, Some(120 | 123), _) => self.held.retain(|&(c, _)| c != ch),
            _ => {}
        }
    }

    fn next_block(&mut self, data: Vec<u8>, sent: usize) {
        let n = (data.len() - sent.min(data.len())).min(BLOCK);
        self.out.push_back((n as u32).to_be_bytes().to_vec());
        if n == 0 {
            self.mode = Mode::Idle;
            return;
        }
        for chunk in data[sent..sent + n].chunks(4096) {
            self.out.push_back(chunk.to_vec());
        }
        self.mode = Mode::Download { data, sent: sent + n };
    }

    fn next_request_with_size(&mut self, size: usize) {
        if let Mode::Upload { file, .. } = &mut self.mode {
            file.reserve(size);
        }
        self.upload_size = size;
        self.next_request();
    }

    fn next_request(&mut self) {
        let size = self.upload_size;
        let Mode::Upload {
            kind,
            name,
            file,
            offset,
            want,
            got,
        } = &mut self.mode
        else {
            return;
        };
        *offset += *want;
        let remaining = size.saturating_sub(*offset);
        if remaining == 0 && *kind == 0x40 {
            let (name, bytes) = (name.clone(), std::mem::take(file));
            self.out.push_back(vec![0]);
            self.mode = Mode::Idle;
            self.disk_store(&name, bytes);
            return;
        }
        if remaining == 0 {
            let k = match kind {
                0x20 => 0,
                0x22 => 1,
                _ => 2,
            };
            let base = name
                .rsplit_once('.')
                .map_or(name.as_str(), |(b, _)| b)
                .to_string();
            let bytes = std::mem::take(file);
            self.out.push_back(vec![0]);
            self.out.push_back(vec![0, 0, 0, [4, 2, 1][k]]);
            self.mode = Mode::Idle;
            let list = self.list(k);
            match list.iter().position(|e| e.0 == base) {
                Some(i) => list[i].1 = bytes,
                None => list.push((base, bytes)),
            }
            return;
        }
        *want = remaining.min(BLOCK);
        *got = 0;
        let mut req = (*offset as u32).to_be_bytes().to_vec();
        req.extend_from_slice(&(*want as u32).to_be_bytes());
        self.out.push_back(req);
    }
}

impl Transport for Simulator {
    fn write(&mut self, packet: &[u8]) -> io::Result<()> {
        let in_upload_data = matches!(&self.mode, Mode::Upload { want, got, .. } if got < want);
        if packet.first() == Some(&sysex::WRAP) && packet.len() >= 3 && !in_upload_data {
            // A wrapped MIDI channel message (a note from the keyboard): the
            // simulator makes no sound, but counts the voices it would play.
            if self.pending.is_empty() && packet.get(3).is_some_and(|&b| b != 0xF0) {
                if sysex::is_channel_message(&packet[3..]) {
                    self.play(&packet[3..]);
                }
                return Ok(());
            }
            self.pending.extend_from_slice(&packet[3..]);
            if self.pending.last() == Some(&0xF7) {
                let bytes = std::mem::take(&mut self.pending);
                // F0 47 5E 20 00 00 <section> <item> <data…> F7 (no checksum, as
                // with checksums disabled on the real sampler).
                if bytes.len() >= 9 {
                    let msg = Message::new(bytes[6], bytes[7], bytes[8..bytes.len() - 1].to_vec());
                    self.handle(msg);
                }
            }
            return Ok(());
        }
        self.handle_raw(packet);
        Ok(())
    }

    fn read(&mut self, max_len: usize, _timeout: Duration) -> io::Result<Vec<u8>> {
        let mut packet = self
            .out
            .pop_front()
            .ok_or_else(|| io::Error::from(io::ErrorKind::TimedOut))?;
        if packet.len() > max_len {
            // A shorter read leaves the rest for the next one, as on USB.
            let rest = packet.split_off(max_len);
            self.out.push_front(rest);
        }
        Ok(packet)
    }
}
