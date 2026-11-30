use serde::{Deserialize, Serialize};
use std::{
    collections::BTreeMap,
    fs::{self, File, OpenOptions},
    io::{self, Read, Write},
    path::PathBuf,
    sync::{
        Arc, Mutex,
        mpsc::{self, RecvTimeoutError, SyncSender},
    },
    thread,
    time::Duration,
};
use tauri::{PhysicalPosition, PhysicalSize};

const VERSION: u32 = 1;
const MAX_BYTES: u64 = 128 * 1024;

#[derive(Clone, Copy, Default, Deserialize, Serialize)]
pub(super) struct PanelLayout {
    pub floating: bool,
    pub bounds: Option<Bounds>,
}

#[derive(Clone, Copy, Deserialize, Serialize)]
pub(super) struct Bounds {
    pub x: i32,
    pub y: i32,
    pub width: u32,
    pub height: u32,
}

impl Bounds {
    pub fn update_position(&mut self, position: PhysicalPosition<i32>) {
        self.x = position.x;
        self.y = position.y;
    }

    pub fn update_size(&mut self, size: PhysicalSize<u32>) {
        self.width = size.width;
        self.height = size.height;
    }

    pub fn fits(self, origin: PhysicalPosition<i32>, size: PhysicalSize<u32>) -> bool {
        let (x, y) = (i64::from(self.x), i64::from(self.y));
        let (left, top) = (i64::from(origin.x), i64::from(origin.y));
        self.width >= 260
            && self.height >= 180
            && x >= left
            && y >= top
            && x + i64::from(self.width) <= left + i64::from(size.width)
            && y + i64::from(self.height) <= top + i64::from(size.height)
    }
}

#[derive(Clone, Deserialize, Serialize)]
struct LayoutFile {
    version: u32,
    panels: BTreeMap<String, PanelLayout>,
}

struct LayoutState {
    file: LayoutFile,
    generation: u64,
    saved_generation: u64,
}

#[cfg(feature = "native-gpu-smoke")]
#[derive(Clone, Copy, PartialEq, Eq)]
#[doc(hidden)]
pub enum LayoutSavePoint {
    BeforeReplace,
    AfterReplace,
}

#[cfg(feature = "native-gpu-smoke")]
type SaveObserver = Box<dyn Fn(LayoutSavePoint, &std::path::Path) + Send + Sync>;

pub(super) struct Layout {
    path: PathBuf,
    state: Mutex<LayoutState>,
    writer: Mutex<()>,
    #[cfg(feature = "native-gpu-smoke")]
    pub observer: std::sync::OnceLock<SaveObserver>,
}

impl Layout {
    pub fn open(path: PathBuf) -> io::Result<Self> {
        let mut bytes = Vec::new();
        match File::open(&path) {
            Ok(file) => {
                file.take(MAX_BYTES + 1).read_to_end(&mut bytes)?;
            }
            Err(error) if error.kind() == io::ErrorKind::NotFound => {}
            Err(error) => return Err(error),
        }
        let state = (bytes.len() as u64 <= MAX_BYTES)
            .then(|| serde_json::from_slice::<LayoutFile>(&bytes).ok())
            .flatten()
            .filter(|file| file.version == VERSION)
            .unwrap_or_else(|| LayoutFile {
                version: VERSION,
                panels: BTreeMap::new(),
            });
        Ok(Self {
            path,
            state: Mutex::new(LayoutState {
                file: state,
                generation: 0,
                saved_generation: 0,
            }),
            writer: Mutex::new(()),
            #[cfg(feature = "native-gpu-smoke")]
            observer: std::sync::OnceLock::new(),
        })
    }

    /// One worker per workspace, with at most one queued geometry notification.
    pub fn start_autosave(self: &Arc<Self>) -> io::Result<SyncSender<()>> {
        let (sender, receiver) = mpsc::sync_channel(1);
        let layout = Arc::downgrade(self);
        thread::Builder::new()
            .name("threex-panel-layout".into())
            .spawn(move || {
                while receiver.recv().is_ok() {
                    loop {
                        match receiver.recv_timeout(Duration::from_millis(250)) {
                            Ok(()) => continue,
                            Err(RecvTimeoutError::Disconnected) => return,
                            Err(RecvTimeoutError::Timeout) => break,
                        }
                    }
                    let Some(layout) = layout.upgrade() else {
                        return;
                    };
                    if let Err(error) = layout.save() {
                        eprintln!("Could not autosave workspace panel layout: {error}");
                    }
                }
            })?;
        Ok(sender)
    }

    pub fn get(&self, label: &str) -> PanelLayout {
        self.state
            .lock()
            .unwrap()
            .file
            .panels
            .get(label)
            .copied()
            .unwrap_or_default()
    }

    pub fn update(&self, label: &str, change: impl FnOnce(&mut PanelLayout)) {
        let mut state = self.state.lock().unwrap();
        change(state.file.panels.entry(label.into()).or_default());
        state.generation = state.generation.wrapping_add(1);
    }

    pub fn save(&self) -> io::Result<()> {
        let _writer = self.writer.lock().unwrap();
        let (snapshot, generation) = {
            let state = self.state.lock().unwrap();
            if state.generation == state.saved_generation {
                return Ok(());
            }
            (state.file.clone(), state.generation)
        };
        let parent = self
            .path
            .parent()
            .filter(|path| !path.as_os_str().is_empty())
            .unwrap_or_else(|| std::path::Path::new("."));
        let id = threex_storage::new_session_id()?;
        let temp = parent.join(format!(".threex-layout-{id}.tmp"));
        let mut file = OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&temp)?;
        let result = (|| {
            let bytes = serde_json::to_vec(&snapshot)?;
            file.write_all(&bytes)?;
            file.sync_all()?;
            drop(file);
            #[cfg(feature = "native-gpu-smoke")]
            if let Some(observer) = self.observer.get() {
                observer(LayoutSavePoint::BeforeReplace, &temp);
            }
            fs::rename(&temp, &self.path)?;
            #[cfg(feature = "native-gpu-smoke")]
            if let Some(observer) = self.observer.get() {
                observer(LayoutSavePoint::AfterReplace, &temp);
            }
            #[cfg(unix)]
            File::open(parent)?.sync_all()?;
            Ok(())
        })();
        if result.is_err() {
            let _ = fs::remove_file(temp);
        } else {
            self.state.lock().unwrap().saved_generation = generation;
        }
        result
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn layout_restores_placement_and_bounds_after_corrupt_file() {
        let root = std::env::temp_dir().join(format!(
            "threex-layout-test-{}",
            threex_storage::new_session_id().unwrap()
        ));
        fs::create_dir(&root).unwrap();
        let file = root.join("layout.json");
        fs::write(&file, b"{").unwrap();
        let layout = Layout::open(file.clone()).unwrap();
        assert!(!layout.get("jobs").floating);
        layout.update("jobs", |panel| {
            panel.floating = true;
            panel.bounds = Some(Bounds {
                x: -500,
                y: 60,
                width: 400,
                height: 300,
            });
        });
        layout.save().unwrap();
        drop(layout);
        let layout = Layout::open(file.clone()).unwrap();
        assert!(layout.get("jobs").floating);
        assert_eq!(layout.get("jobs").bounds.unwrap().x, -500);
        layout.update("jobs", |panel| panel.floating = false);
        layout.save().unwrap();
        let docked = Layout::open(file).unwrap().get("jobs");
        assert!(!docked.floating);
        assert_eq!(docked.bounds.unwrap().width, 400);
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn saved_bounds_require_an_available_work_area() {
        let bounds = Bounds {
            x: -900,
            y: 100,
            width: 420,
            height: 380,
        };
        let size = PhysicalSize::new(1000, 700);
        assert!(bounds.fits(PhysicalPosition::new(-1000, 0), size));
        assert!(!bounds.fits(PhysicalPosition::new(0, 0), size));
        assert!(
            !Bounds {
                width: u32::MAX,
                ..bounds
            }
            .fits(PhysicalPosition::new(-1000, 0), size)
        );
    }
}
