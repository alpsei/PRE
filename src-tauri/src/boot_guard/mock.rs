//! Test double for [`BootOps`]: the "ESP" is a temp directory and nothing else is touched.

use std::cell::{Cell, RefCell};
use std::path::{Path, PathBuf};

use super::{BootEntry, BootOps, MountedEsp, PartitionInfo};

pub struct MockBootOps {
    pub root: PathBuf,
    pub uuid: Option<String>,
    pub partitions: Vec<PartitionInfo>,
    pub entries: RefCell<Vec<BootEntry>>,
    pub registered: RefCell<Vec<BootEntry>>,
    pub mounts: Cell<u32>,
    pub unmounts: Cell<u32>,
    pub fail_mount: bool,
    pub fail_entries: bool,
    pub fail_register: bool,
}

impl MockBootOps {
    pub fn new(root: &Path, uuid: Option<&str>) -> Self {
        MockBootOps {
            root: root.to_path_buf(),
            uuid: uuid.map(str::to_string),
            partitions: Vec::new(),
            entries: RefCell::new(Vec::new()),
            registered: RefCell::new(Vec::new()),
            mounts: Cell::new(0),
            unmounts: Cell::new(0),
            fail_mount: false,
            fail_entries: false,
            fail_register: false,
        }
    }
}

impl BootOps for MockBootOps {
    fn partitions(&self) -> Result<Vec<PartitionInfo>, String> {
        Ok(self.partitions.clone())
    }

    fn mount_esp(&self) -> Result<MountedEsp, String> {
        if self.fail_mount {
            return Err("no EFI System Partition (legacy BIOS?)".into());
        }
        self.mounts.set(self.mounts.get() + 1);
        Ok(MountedEsp { root: self.root.clone(), uuid: self.uuid.clone() })
    }

    fn unmount_esp(&self, _esp: &MountedEsp) -> Result<(), String> {
        self.unmounts.set(self.unmounts.get() + 1);
        Ok(())
    }

    fn boot_entries(&self) -> Result<Vec<BootEntry>, String> {
        if self.fail_entries {
            return Err("bcdedit failed".into());
        }
        Ok(self.entries.borrow().clone())
    }

    fn register_entry(&self, _esp: &MountedEsp, entry: &BootEntry) -> Result<(), String> {
        if self.fail_register {
            return Err("access denied".into());
        }
        self.registered.borrow_mut().push(entry.clone());
        self.entries.borrow_mut().push(entry.clone());
        Ok(())
    }
}
