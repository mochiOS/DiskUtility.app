use std::collections::BTreeSet;

pub type Id = u64;
const GIB: u64 = 1024 * 1024 * 1024;
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    Disk,
    Partition,
    Volume,
    Unallocated,
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum InventoryIssue {
    Unavailable,
    UnsupportedPlatform,
    AccessDenied,
    RefreshFailed,
}
#[derive(Clone, Debug)]
pub struct Node {
    pub id: Id,
    pub parent: Option<Id>,
    pub name: String,
    pub kind: Kind,
    pub bytes: u64,
    pub used: Option<u64>,
    pub format: Option<String>,
    pub mount: Option<String>,
    pub read_only: Option<bool>,
    pub removable: Option<bool>,
    pub start_sector: Option<u64>,
    pub sector_bytes: Option<u32>,
    pub capacity_from_partition_map: bool,
}
impl Node {
    pub fn free(&self) -> Option<u64> {
        self.bytes.checked_sub(self.used?)
    }
}
pub struct Model {
    pub nodes: Vec<Node>,
    pub selected: Option<Id>,
    pub expanded: BTreeSet<Id>,
    pub preview: bool,
    pub detail_open: bool,
    pub loading: bool,
    pub error: Option<InventoryIssue>,
    pub partial: bool,
}
impl Model {
    pub fn new() -> Self {
        #[cfg(target_os = "linux")]
        if std::env::var("MOCHIOS_PREVIEW_DISK_UTILITY_DEMO").as_deref() != Ok("0") {
            return Self::sample();
        }
        Self {
            nodes: vec![],
            selected: None,
            expanded: BTreeSet::new(),
            preview: false,
            detail_open: false,
            loading: false,
            error: None,
            partial: false,
        }
    }
    pub fn apply_snapshot(&mut self, snapshot: appcore::storage::Snapshot) {
        let was_empty = self.nodes.is_empty();
        let old_selected = self.selected;
        self.nodes = snapshot
            .entries
            .into_iter()
            .map(|entry| Node {
                id: entry.id,
                parent: entry.parent,
                name: entry.name,
                kind: match entry.kind {
                    appcore::storage::Kind::Disk => Kind::Disk,
                    appcore::storage::Kind::Partition => Kind::Partition,
                    appcore::storage::Kind::Volume => Kind::Volume,
                    appcore::storage::Kind::OutsidePartitions => Kind::Unallocated,
                },
                capacity_from_partition_map: entry.capacity_from_partition_map,
                bytes: entry.capacity,
                used: entry.used,
                format: entry.format,
                mount: entry.mount,
                read_only: entry.read_only,
                removable: None,
                start_sector: matches!(
                    entry.kind,
                    appcore::storage::Kind::Partition | appcore::storage::Kind::OutsidePartitions
                )
                .then_some(entry.start_sector),
                sector_bytes: (entry.sector_bytes != 0).then_some(entry.sector_bytes),
            })
            .collect();
        self.selected = old_selected
            .filter(|id| self.node(*id).is_some())
            .or_else(|| self.nodes.iter().find(|n| n.parent.is_none()).map(|n| n.id));
        let ids: BTreeSet<_> = self.nodes.iter().map(|n| n.id).collect();
        self.expanded.retain(|id| ids.contains(id));
        if was_empty {
            self.expanded.extend(
                self.nodes
                    .iter()
                    .filter(|n| n.parent.is_none())
                    .map(|n| n.id),
            );
        }
        self.detail_open &= old_selected.is_some() && old_selected == self.selected;
        // A read-only System volume is normal. On the first inventory only,
        // surface a read-only Data mount without stealing selection on refresh.
        if was_empty
            && let Some(id) = self.nodes.iter().find(|node| {
                node.kind == Kind::Volume && node.mount.as_deref() == Some("/")
                    && node.read_only == Some(true)
            }).map(|node| node.id)
        {
            self.select(id);
        }
        self.preview = false;
        self.loading = false;
        self.partial = snapshot.physical_inventory_unavailable;
        self.error = (self.partial && self.nodes.is_empty())
            .then_some(InventoryIssue::Unavailable);
    }
    pub fn load_failed(&mut self, error: appcore::Error) {
        self.loading = false;
        self.error = Some(match error {
            appcore::Error::UnsupportedPlatform => InventoryIssue::UnsupportedPlatform,
            appcore::Error::System(13) => InventoryIssue::AccessDenied,
            _ => InventoryIssue::RefreshFailed,
        });
    }
    pub fn node(&self, id: Id) -> Option<&Node> {
        self.nodes.iter().find(|n| n.id == id)
    }
    pub fn children(&self, id: Id) -> impl Iterator<Item = &Node> {
        self.nodes.iter().filter(move |n| n.parent == Some(id))
    }
    pub fn select(&mut self, id: Id) -> bool {
        if self.node(id).is_none() {
            return false;
        }
        self.selected = Some(id);
        let mut parent = self.node(id).and_then(|n| n.parent);
        for _ in 0..self.nodes.len() {
            let Some(id) = parent else {
                break;
            };
            self.expanded.insert(id);
            parent = self.node(id).and_then(|n| n.parent);
        }
        self.detail_open = true;
        true
    }
    pub fn toggle(&mut self, id: Id) {
        if self.children(id).next().is_none() {
            return;
        }
        if !self.expanded.remove(&id) {
            self.expanded.insert(id);
        }
    }
    pub fn visible(&self) -> Vec<(Id, usize)> {
        fn append(m: &Model, parent: Option<Id>, depth: usize, out: &mut Vec<(Id, usize)>) {
            for n in m.nodes.iter().filter(|n| n.parent == parent) {
                out.push((n.id, depth));
                if m.expanded.contains(&n.id) {
                    append(m, Some(n.id), depth + 1, out);
                }
            }
        }
        let mut result = vec![];
        append(self, None, 0, &mut result);
        result
    }
    // A warning can belong to a different disk. The owner reports every
    // extent, including outside-partition ranges, for a complete map.
    pub fn has_partition_map(&self, disk: &Node) -> bool {
        if disk.kind != Kind::Disk || disk.bytes == 0 {
            return false;
        }
        let mut end = 0;
        for child in self.children(disk.id) {
            if !matches!(child.kind, Kind::Partition | Kind::Unallocated) || child.bytes == 0 {
                return false;
            }
            if !self.preview {
                let start = child.start_sector.and_then(|start| {
                    start.checked_mul(u64::from(disk.sector_bytes.filter(|&s| s != 0)?))
                });
                if start != Some(end) {
                    return false;
                }
            }
            let Some(next) = end.checked_add(child.bytes) else { return false };
            end = next;
        }
        end == disk.bytes
    }

    pub fn disk_for(&self, mut id: Id) -> Option<&Node> {
        for _ in 0..self.nodes.len() {
            let n = self.node(id)?;
            match n.parent {
                Some(parent) => id = parent,
                None => return Some(n),
            }
        }
        None
    }
    pub fn refresh(&mut self) {
        if !self.preview {
            return;
        }
        let selected = self.selected;
        let expanded = self.expanded.clone();
        let detail = self.detail_open;
        let mut updated = Self::sample();
        updated.selected = selected.filter(|id| updated.node(*id).is_some());
        updated.expanded = expanded
            .into_iter()
            .filter(|id| updated.node(*id).is_some())
            .collect();
        updated.detail_open = detail && updated.selected.is_some();
        *self = updated;
    }
    // Fixtures belong to the preview only. Native startup never calls this path.
    #[cfg(any(target_os = "linux", test))]
    pub fn sample() -> Self {
        let mut nodes = vec![];
        let mut add = |id,
                       parent,
                       name: &str,
                       kind,
                       bytes,
                       used,
                       format: Option<&str>,
                       mount: Option<&str>,
                       read_only,
                       removable| {
            nodes.push(Node {
                id,
                parent,
                name: name.into(),
                kind,
                bytes,
                used,
                format: format.map(str::to_owned),
                mount: mount.map(str::to_owned),
                read_only: Some(read_only),
                removable: Some(removable),
                start_sector: None,
                sector_bytes: None,
                capacity_from_partition_map: false,
            });
        };
        add(
            1,
            None,
            "Preview SSD",
            Kind::Disk,
            512 * GIB,
            None,
            None,
            None,
            false,
            false,
        );
        for (id, name, size, used, format, mount, read_only) in [
            (10, "EFI", GIB / 2, GIB / 8, "FAT32", None, true),
            (
                20,
                "System A",
                32 * GIB,
                12 * GIB,
                "ext4",
                Some("/system"),
                true,
            ),
            (30, "System B", 32 * GIB, 10 * GIB, "ext4", None, true),
            (
                40,
                "Data",
                383 * GIB + GIB / 2,
                128 * GIB,
                "ext4",
                Some("/"),
                false,
            ),
        ] {
            add(
                id,
                Some(1),
                name,
                Kind::Partition,
                size,
                None,
                None,
                None,
                read_only,
                false,
            );
            add(
                id + 1,
                Some(id),
                name,
                Kind::Volume,
                size,
                Some(used),
                Some(format),
                mount,
                read_only,
                false,
            );
        }
        add(
            50,
            Some(1),
            "Unallocated",
            Kind::Unallocated,
            64 * GIB,
            None,
            None,
            None,
            false,
            false,
        );
        add(
            100,
            None,
            "Preview USB Drive",
            Kind::Disk,
            64 * GIB,
            None,
            None,
            None,
            false,
            true,
        );
        add(
            110,
            Some(100),
            "Projects",
            Kind::Partition,
            64 * GIB,
            None,
            None,
            None,
            false,
            true,
        );
        add(
            111,
            Some(110),
            "Projects",
            Kind::Volume,
            64 * GIB,
            Some(21 * GIB),
            Some("ext4"),
            Some("/volumes/Projects"),
            false,
            true,
        );
        Self {
            nodes,
            selected: Some(1),
            expanded: [1, 100].into_iter().collect(),
            preview: true,
            detail_open: false,
            loading: false,
            error: None,
            partial: false,
        }
    }
    #[cfg(not(any(target_os = "linux", test)))]
    fn sample() -> Self {
        unreachable!("preview fixtures are not available")
    }
}
pub fn bytes(value: u64) -> String {
    if value >= GIB {
        format!("{:.1} GiB", value as f64 / GIB as f64)
    } else if value >= 1024 * 1024 {
        format!("{:.0} MiB", value as f64 / (1024.0 * 1024.0))
    } else {
        format!("{value} bytes")
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn a_partial_disk_does_not_hide_a_complete_neighbor() {
        let mut m = Model::sample();
        m.preview = false;
        m.partial = true;
        for n in &mut m.nodes {
            n.sector_bytes = Some(512);
            n.start_sector = Some(0);
        }
        assert!(!m.has_partition_map(m.node(1).unwrap()));
        assert!(m.has_partition_map(m.node(100).unwrap()));
        m.nodes.iter_mut().find(|n| n.id == 110).unwrap().start_sector = Some(1);
        assert!(!m.has_partition_map(m.node(100).unwrap()));
    }

    #[test]
    fn disk_segments_cover_capacity_without_using_volume_free_space() {
        let m = Model::sample();
        for disk in m.nodes.iter().filter(|n| n.kind == Kind::Disk) {
            assert_eq!(
                m.children(disk.id).map(|n| n.bytes).sum::<u64>(),
                disk.bytes
            );
            assert!(disk.free().is_none());
        }
        let data = m.node(41).unwrap();
        assert_eq!(data.free(), Some(data.bytes - 128 * GIB));
        assert_eq!(m.node(50).unwrap().kind, Kind::Unallocated);
    }
    #[test]
    fn tree_disclosure_and_refresh_keep_identity_and_selection() {
        let mut m = Model::sample();
        assert!(!m.visible().iter().any(|(id, _)| *id == 41));
        m.toggle(40);
        assert!(m.visible().contains(&(41, 2)));
        assert!(m.select(41));
        assert!(!m.select(999));
        m.refresh();
        assert_eq!(m.selected, Some(41));
        assert!(m.expanded.contains(&40));
        assert_eq!(m.disk_for(41).unwrap().id, 1);
        m.toggle(1);
        assert!(!m.visible().iter().any(|(id, _)| *id == 41));
        assert_eq!(m.selected, Some(41));
    }
    #[test]
    fn unknown_and_invalid_usage_never_looks_like_zero_free() {
        let mut n = Model::sample().node(41).unwrap().clone();
        n.used = None;
        assert_eq!(n.free(), None);
        n.used = Some(n.bytes + 1);
        assert_eq!(n.free(), None);
        n.bytes = 0;
        n.used = Some(0);
        assert_eq!(n.free(), Some(0));
    }
    fn snapshot() -> appcore::storage::Snapshot {
        appcore::storage::Snapshot {
            physical_inventory_unavailable: false,
            entries: Model::sample()
                .nodes
                .into_iter()
                .map(|n| appcore::storage::Entry {
                    id: n.id,
                    parent: n.parent,
                    name: n.name,
                    capacity: n.bytes,
                    used: n.used,
                    read_only: n.read_only,
                    format: n.format,
                    mount: n.mount,
                    start_sector: 0,
                    sector_bytes: 0,
                    capacity_from_partition_map: false,
                    kind: match n.kind {
                        Kind::Disk => appcore::storage::Kind::Disk,
                        Kind::Partition => appcore::storage::Kind::Partition,
                        Kind::Volume => appcore::storage::Kind::Volume,
                        Kind::Unallocated => appcore::storage::Kind::OutsidePartitions,
                    },
                })
                .collect(),
        }
    }
    #[test]
    fn first_inventory_reveals_only_confirmed_read_only_data() {
        for access in [None, Some(false), Some(true)] {
            let mut model = Model::sample();
            model.nodes.clear();
            model.selected = None;
            model.expanded.clear();
            model.detail_open = false;
            let mut inventory = snapshot();
            inventory.entries.iter_mut().find(|e| e.id == 41).unwrap().read_only = access;
            model.apply_snapshot(inventory.clone());
            assert_eq!(model.detail_open, access == Some(true));
            if access == Some(true) {
                assert_eq!(model.selected, Some(41));
                assert!(model.visible().contains(&(41, 2)));
            } else {
                assert_eq!(model.selected, Some(1));
            }
            assert!(model.select(11));
            model.apply_snapshot(inventory);
            assert_eq!(model.selected, Some(11));
        }
    }

    #[test]
    fn live_refresh_keeps_selection_and_failed_refresh_keeps_known_data() {
        let mut m = Model::sample();
        m.select(41);
        m.loading = true;
        let mut update = snapshot();
        update.entries.reverse();
        m.apply_snapshot(update);
        assert!(!m.preview && !m.loading);
        assert_eq!(m.selected, Some(41));
        assert!(m.detail_open && m.expanded.contains(&40));
        let count = m.nodes.len();
        m.loading = true;
        m.load_failed(appcore::Error::System(13));
        assert_eq!(m.nodes.len(), count);
        assert_eq!(m.selected, Some(41));
        assert_eq!(m.error, Some(InventoryIssue::AccessDenied));
        assert!(!m.loading);
        let mut update = snapshot();
        update.entries.retain(|n| n.id != 41);
        m.apply_snapshot(update);
        assert!(!m.detail_open);
        assert_ne!(m.selected, Some(41));
        assert!(m.error.is_none());
    }
    #[test]
    fn partial_snapshots_do_not_invent_missing_device_attributes() {
        let mut m = Model::sample();
        let mut update = snapshot();
        update.physical_inventory_unavailable = true;
        update.entries.retain(|n| n.id == 41);
        update.entries[0].parent = None;
        update.entries[0].read_only = None;
        m.apply_snapshot(update);
        assert!(m.partial);
        assert_eq!(m.selected, Some(41));
        assert_eq!(m.nodes[0].read_only, None);
        assert_eq!(m.nodes[0].removable, None);
        assert_eq!(m.nodes[0].free(), Some(m.nodes[0].bytes - 128 * GIB));
    }
}
