//! Provider-neutral content-addressed asset store, draft/commit scene reducer,
//! and renderer-neutral structured command protocol for issue #1.
//!
//! Keeps `Shoreline` / `SignalView` independent while adding:
//! - Content-addressed GLB storage with deduplication, explicit quotas, and
//!   clean-host persistence (`AssetStore`)
//! - Explicit visibility separation (`PrivateDraft`, `RegionCommitted`,
//!   `SharedPublic`)
//! - Private draft preview with local undo and selective region commit
//!   (`DraftSession`)
//! - Persistent object instances separating reusable `asset_sha256` and
//!   `material_version` from `instance_id`, `region`, `owner`, `placement_cm`,
//!   `tint_rgb`, `collision_cm`, and receipts (`Scene`)
//! - Deterministic `world-v1` checkpoint save/restore and a line-oriented
//!   structured JSON command handler for interchangeable desktop and CLI clients

use crate::{
    Bounds, Visitor,
    glb::{AdmissionError, AdmissionLimits, AdmittedAsset, admit_glb},
};
use std::collections::BTreeMap;
use std::fmt;
use std::fs::{self, OpenOptions};
use std::io::{self, Read, Write};
use std::path::Path;

const WORLD_MAGIC: &[u8; 8] = b"world-v1";
const MAX_SCENE_EDITS: usize = 1024;
const MAX_CHECKPOINT_BYTES: u64 = 512 * 1024;
const MAX_ID_LEN: usize = 64;

/// Explicit quotas for the content-addressed asset store.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct StoreQuota {
    pub max_assets: usize,
    pub max_total_bytes: usize,
}

impl Default for StoreQuota {
    fn default() -> Self {
        Self {
            max_assets: 64,
            max_total_bytes: 16 * 1024 * 1024,
        }
    }
}

/// Asset visibility tier. Viewing or placing never promotes an asset to public.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AssetVisibility {
    PrivateDraft,
    RegionCommitted,
    SharedPublic,
}

impl AssetVisibility {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::PrivateDraft => "private_draft",
            Self::RegionCommitted => "region_committed",
            Self::SharedPublic => "shared_public",
        }
    }
}

/// Stored asset entry keyed by SHA-256 content hash.
#[derive(Debug, Clone, PartialEq)]
pub struct StoredAsset {
    pub admitted: AdmittedAsset,
    pub bytes: Vec<u8>,
    pub visibility: AssetVisibility,
}

/// Receipt returned when admitting GLB bytes into an `AssetStore`.
#[derive(Debug, Clone, PartialEq)]
pub struct StoreReceipt {
    pub admitted: AdmittedAsset,
    pub deduplicated: bool,
    pub total_stored_assets: usize,
    pub total_stored_bytes: usize,
}

/// Errors returned by `AssetStore` admission, quota, or persistence operations.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum StoreError {
    Admission(AdmissionError),
    QuotaAssets {
        limit: usize,
    },
    QuotaBytes {
        used: usize,
        incoming: usize,
        limit: usize,
    },
    UnknownAsset(String),
    InvalidHash(String),
    DigestMismatch {
        expected: String,
        actual: String,
    },
    Io(String),
}

impl fmt::Display for StoreError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Admission(e) => write!(f, "admission failed: {e}"),
            Self::QuotaAssets { limit } => {
                write!(f, "asset store count quota exceeded (limit {limit})")
            }
            Self::QuotaBytes {
                used,
                incoming,
                limit,
            } => write!(
                f,
                "asset store byte quota exceeded (used {used} + incoming {incoming} > limit {limit})"
            ),
            Self::UnknownAsset(h) => write!(f, "unknown asset hash: {h}"),
            Self::InvalidHash(h) => write!(f, "invalid sha256 asset hash: {h}"),
            Self::DigestMismatch { expected, actual } => {
                write!(
                    f,
                    "stored asset digest mismatch: expected {expected}, got {actual}"
                )
            }
            Self::Io(msg) => write!(f, "store io error: {msg}"),
        }
    }
}

impl std::error::Error for StoreError {}

/// Outcome of resolving a referenced asset hash for rendering.
/// Missing bytes produce a visible primitive fallback, never silent object loss.
#[derive(Debug, Clone, PartialEq)]
pub enum MeshResolution<'a> {
    Admitted(&'a AdmittedAsset),
    PrimitiveFallback {
        missing_sha256: String,
        collision_cm: Bounds,
    },
}

/// Content-addressed deduplicating store for admitted static GLB assets.
#[derive(Debug, Clone)]
pub struct AssetStore {
    quota: StoreQuota,
    entries: BTreeMap<String, StoredAsset>,
    total_bytes: usize,
}

impl Default for AssetStore {
    fn default() -> Self {
        Self::new(StoreQuota::default())
    }
}

impl AssetStore {
    pub fn new(quota: StoreQuota) -> Self {
        Self {
            quota,
            entries: BTreeMap::new(),
            total_bytes: 0,
        }
    }

    pub fn quota(&self) -> StoreQuota {
        self.quota
    }

    pub fn asset_count(&self) -> usize {
        self.entries.len()
    }

    pub fn total_bytes(&self) -> usize {
        self.total_bytes
    }

    pub fn get(&self, sha256: &str) -> Option<&StoredAsset> {
        self.entries.get(sha256)
    }

    /// Admit GLB bytes via `admit_glb` and store by SHA-256 with deduplication.
    pub fn admit_and_store(
        &mut self,
        bytes: &[u8],
        limits: &AdmissionLimits,
    ) -> Result<StoreReceipt, StoreError> {
        let admitted = admit_glb(bytes, limits).map_err(StoreError::Admission)?;
        if let Some(existing) = self.entries.get(&admitted.sha256) {
            return Ok(StoreReceipt {
                admitted: existing.admitted.clone(),
                deduplicated: true,
                total_stored_assets: self.entries.len(),
                total_stored_bytes: self.total_bytes,
            });
        }
        if self.entries.len() >= self.quota.max_assets {
            return Err(StoreError::QuotaAssets {
                limit: self.quota.max_assets,
            });
        }
        let next_bytes = self
            .total_bytes
            .checked_add(bytes.len())
            .filter(|&sum| sum <= self.quota.max_total_bytes)
            .ok_or(StoreError::QuotaBytes {
                used: self.total_bytes,
                incoming: bytes.len(),
                limit: self.quota.max_total_bytes,
            })?;

        let hash = admitted.sha256.clone();
        self.entries.insert(
            hash,
            StoredAsset {
                admitted: admitted.clone(),
                bytes: bytes.to_vec(),
                visibility: AssetVisibility::PrivateDraft,
            },
        );
        self.total_bytes = next_bytes;
        Ok(StoreReceipt {
            admitted,
            deduplicated: false,
            total_stored_assets: self.entries.len(),
            total_stored_bytes: self.total_bytes,
        })
    }

    pub fn set_visibility(
        &mut self,
        sha256: &str,
        visibility: AssetVisibility,
    ) -> Result<(), StoreError> {
        let entry = self
            .entries
            .get_mut(sha256)
            .ok_or_else(|| StoreError::UnknownAsset(sha256.to_owned()))?;
        entry.visibility = visibility;
        Ok(())
    }

    /// Resolve a referenced asset hash; returns `PrimitiveFallback` if absent.
    pub fn resolve_mesh<'a>(&'a self, sha256: &str, collision_cm: Bounds) -> MeshResolution<'a> {
        match self.entries.get(sha256) {
            Some(stored) => MeshResolution::Admitted(&stored.admitted),
            None => MeshResolution::PrimitiveFallback {
                missing_sha256: sha256.to_owned(),
                collision_cm,
            },
        }
    }

    /// Persist all stored GLB blobs as `<sha256>.glb` inside `dir`.
    pub fn save_dir(&self, dir: &Path) -> Result<(), StoreError> {
        fs::create_dir_all(dir).map_err(|e| StoreError::Io(e.to_string()))?;
        for (hash, stored) in &self.entries {
            if !is_valid_sha256_hex(hash) {
                return Err(StoreError::InvalidHash(hash.clone()));
            }
            let target = dir.join(format!("{hash}.glb"));
            if target.exists() {
                let existing = fs::read(&target).map_err(|e| StoreError::Io(e.to_string()))?;
                if existing == stored.bytes {
                    continue;
                }
                return Err(StoreError::Io(format!(
                    "conflicting blob already exists at {}",
                    target.display()
                )));
            }
            let mut file = OpenOptions::new()
                .write(true)
                .create_new(true)
                .open(&target)
                .map_err(|e| StoreError::Io(e.to_string()))?;
            file.write_all(&stored.bytes)
                .map_err(|e| StoreError::Io(e.to_string()))?;
            file.sync_all().map_err(|e| StoreError::Io(e.to_string()))?;
        }
        Ok(())
    }

    /// Restore and re-admit every `<sha256>.glb` blob from `dir` on a clean host.
    pub fn load_dir(
        dir: &Path,
        limits: &AdmissionLimits,
        quota: StoreQuota,
    ) -> Result<Self, StoreError> {
        let mut store = Self::new(quota);
        if !dir.exists() {
            return Ok(store);
        }
        let mut paths = Vec::new();
        for entry in fs::read_dir(dir).map_err(|e| StoreError::Io(e.to_string()))? {
            let entry = entry.map_err(|e| StoreError::Io(e.to_string()))?;
            let path = entry.path();
            let meta = fs::symlink_metadata(&path).map_err(|e| StoreError::Io(e.to_string()))?;
            if meta.file_type().is_symlink() || !meta.is_file() {
                return Err(StoreError::Io(format!(
                    "non-regular or symlink entry in asset store: {}",
                    path.display()
                )));
            }
            if path.extension().and_then(|e| e.to_str()) == Some("glb") {
                paths.push(path);
            }
        }
        paths.sort();
        for path in paths {
            let stem = path
                .file_stem()
                .and_then(|s| s.to_str())
                .ok_or_else(|| StoreError::Io(format!("non-utf8 filename: {}", path.display())))?;
            if !is_valid_sha256_hex(stem) {
                return Err(StoreError::InvalidHash(stem.to_owned()));
            }
            let meta = fs::metadata(&path).map_err(|e| StoreError::Io(e.to_string()))?;
            if meta.len() > limits.max_glb_bytes as u64 {
                return Err(StoreError::Admission(AdmissionError::OversizedGlb {
                    bytes: usize::try_from(meta.len()).unwrap_or(usize::MAX),
                    limit: limits.max_glb_bytes,
                }));
            }
            let bytes = fs::read(&path).map_err(|e| StoreError::Io(e.to_string()))?;
            let receipt = store.admit_and_store(&bytes, limits)?;
            if receipt.admitted.sha256 != stem {
                return Err(StoreError::DigestMismatch {
                    expected: stem.to_owned(),
                    actual: receipt.admitted.sha256,
                });
            }
        }
        Ok(store)
    }

    pub fn stats_json(&self) -> String {
        format!(
            r#"{{"schema":1,"asset_count":{},"total_bytes":{},"max_assets":{},"max_total_bytes":{}}}"#,
            self.entries.len(),
            self.total_bytes,
            self.quota.max_assets,
            self.quota.max_total_bytes,
        )
    }
}

/// Integer-centimetre placement and tenth-of-a-degree yaw around +Y.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Placement {
    pub offset_cm: [i32; 3],
    pub yaw_deg_tenths: i32,
}

/// sRGB tint override applied at the instance level without mutating asset bytes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Tint {
    pub rgb: [u8; 3],
}

impl Default for Tint {
    fn default() -> Self {
        Self {
            rgb: [255, 255, 255],
        }
    }
}

/// Durable state of one placed object instance in a region.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ObjectInstance {
    pub instance_id: String,
    pub region: String,
    pub asset_sha256: String,
    pub material_version: u32,
    pub owner: Visitor,
    pub placement: Placement,
    pub tint: Tint,
    pub base_bounds_cm: Bounds,
    pub revision: u64,
    pub last_author: Visitor,
    pub last_operation: u64,
}

impl ObjectInstance {
    /// Conservative world-space collision proxy in integer centimetres.
    pub fn collision_cm(&self) -> Bounds {
        Bounds {
            min: [
                self.base_bounds_cm.min[0].saturating_add(self.placement.offset_cm[0]),
                self.base_bounds_cm.min[1].saturating_add(self.placement.offset_cm[1]),
                self.base_bounds_cm.min[2].saturating_add(self.placement.offset_cm[2]),
            ],
            max: [
                self.base_bounds_cm.max[0].saturating_add(self.placement.offset_cm[0]),
                self.base_bounds_cm.max[1].saturating_add(self.placement.offset_cm[1]),
                self.base_bounds_cm.max[2].saturating_add(self.placement.offset_cm[2]),
            ],
        }
    }
}

/// Structured mutation against the persistent scene.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SceneAction {
    Place {
        instance_id: String,
        region: String,
        asset_sha256: String,
        base_bounds_cm: Bounds,
        placement: Placement,
        tint: Tint,
    },
    Move {
        instance_id: String,
        placement: Placement,
    },
    Tint {
        instance_id: String,
        tint: Tint,
    },
    UpgradeAsset {
        instance_id: String,
        asset_sha256: String,
        base_bounds_cm: Bounds,
    },
    Copy {
        source_instance_id: String,
        new_instance_id: String,
        region: String,
        placement: Placement,
    },
    Rollback {
        instance_id: String,
        target_revision: u64,
    },
    PromoteAsset {
        asset_sha256: String,
    },
}

impl SceneAction {
    fn permits(visitor: Visitor, action: &Self) -> bool {
        match visitor {
            Visitor::Builder => true,
            Visitor::Operator => matches!(
                action,
                Self::Move { .. } | Self::Tint { .. } | Self::Copy { .. } | Self::Rollback { .. }
            ),
            Visitor::Observer => false,
        }
    }

    pub fn target_id(&self) -> &str {
        match self {
            Self::Place { instance_id, .. }
            | Self::Move { instance_id, .. }
            | Self::Tint { instance_id, .. }
            | Self::UpgradeAsset { instance_id, .. }
            | Self::Rollback { instance_id, .. } => instance_id,
            Self::Copy {
                new_instance_id, ..
            } => new_instance_id,
            Self::PromoteAsset { asset_sha256 } => asset_sha256,
        }
    }
}

/// Versioned, idempotent edit request with caller-supplied operation ID and expected revision.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SceneEdit {
    pub id: u64,
    pub expected_revision: u64,
    pub action: SceneAction,
}

/// Durable receipt emitted when a `SceneEdit` is accepted.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SceneReceipt {
    pub author: Visitor,
    pub edit: SceneEdit,
    pub revision: u64,
    pub material_version: u32,
}

impl SceneReceipt {
    pub fn json(&self) -> String {
        format!(
            r#"{{"schema":1,"author":"{}","operation":"{}","expected_revision":{},"revision":{},"material_version":{},"target":"{}"}}"#,
            role_str(self.author),
            self.edit.id,
            self.edit.expected_revision,
            self.revision,
            self.material_version,
            self.edit.action.target_id(),
        )
    }
}

/// Refusal codes when a preview or commit fails validation.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SceneRefusal {
    Forbidden,
    Conflict { expected: u64, actual: u64 },
    ReusedId,
    InvalidIdentifier,
    InvalidHash,
    UnknownAsset,
    UnknownInstance,
    AlreadyExists,
    InvalidRevision,
    Full,
}

impl fmt::Display for SceneRefusal {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Forbidden => write!(f, "forbidden"),
            Self::Conflict { expected, actual } => {
                write!(f, "conflict: expected revision {expected}, actual {actual}")
            }
            Self::ReusedId => write!(f, "reused operation id with different payload"),
            Self::InvalidIdentifier => write!(f, "invalid identifier"),
            Self::InvalidHash => write!(f, "invalid sha256 hash"),
            Self::UnknownAsset => write!(f, "unknown asset"),
            Self::UnknownInstance => write!(f, "unknown instance"),
            Self::AlreadyExists => write!(f, "instance already exists"),
            Self::InvalidRevision => write!(f, "target rollback revision not found"),
            Self::Full => write!(f, "scene history limit reached"),
        }
    }
}

/// Renderer-neutral view of one placed instance for both desktop and CLI clients.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InstanceView {
    pub instance: ObjectInstance,
    pub collision_cm: Bounds,
    pub mesh_available: bool,
    pub asset_visibility: AssetVisibility,
    pub allowed_actions: Vec<&'static str>,
}

impl InstanceView {
    pub fn json(&self) -> String {
        let Bounds {
            min: [x0, y0, z0],
            max: [x1, y1, z1],
        } = self.collision_cm;
        let p = self.instance.placement;
        let t = self.instance.tint.rgb;
        let actions: Vec<String> = self
            .allowed_actions
            .iter()
            .map(|a| format!(r#""{a}""#))
            .collect();
        let mesh_state = if self.mesh_available {
            "admitted"
        } else {
            "primitive_fallback"
        };
        format!(
            concat!(
                r#"{{"schema":1,"instance_id":"{}","region":"{}","revision":{},"#,
                r#""asset_sha256":"{}","material_version":{},"asset_visibility":"{}","#,
                r#""mesh_state":"{}","owner":"{}","last_author":"{}","last_operation":"{}","#,
                r#""placement_cm":[{},{},{}],"yaw_deg_tenths":{},"tint_rgb":[{},{},{}],"#,
                r#""collision_cm":{{"min":[{},{},{}],"max":[{},{},{}]}},"allowed_actions":[{}]}}"#
            ),
            self.instance.instance_id,
            self.instance.region,
            self.instance.revision,
            self.instance.asset_sha256,
            self.instance.material_version,
            self.asset_visibility.as_str(),
            mesh_state,
            role_str(self.instance.owner),
            role_str(self.instance.last_author),
            self.instance.last_operation,
            p.offset_cm[0],
            p.offset_cm[1],
            p.offset_cm[2],
            p.yaw_deg_tenths,
            t[0],
            t[1],
            t[2],
            x0,
            y0,
            z0,
            x1,
            y1,
            z1,
            actions.join(","),
        )
    }
}

/// Private local draft workspace: preview placement/tint/undo before selective commit.
#[derive(Debug, Clone)]
pub struct DraftItem {
    pub instance_id: String,
    pub asset_sha256: String,
    pub base_bounds_cm: Bounds,
    pub placement: Placement,
    pub tint: Tint,
}

#[derive(Debug, Clone, Default)]
pub struct DraftSession {
    items: BTreeMap<String, DraftItem>,
    undo_stack: Vec<BTreeMap<String, DraftItem>>,
}

impl DraftSession {
    pub fn add_or_update(&mut self, item: DraftItem) -> Result<(), SceneRefusal> {
        validate_id(&item.instance_id)?;
        if !is_valid_sha256_hex(&item.asset_sha256) {
            return Err(SceneRefusal::InvalidHash);
        }
        self.undo_stack.push(self.items.clone());
        self.items.insert(item.instance_id.clone(), item);
        Ok(())
    }

    pub fn preview_move(
        &mut self,
        instance_id: &str,
        placement: Placement,
    ) -> Result<(), SceneRefusal> {
        if !self.items.contains_key(instance_id) {
            return Err(SceneRefusal::UnknownInstance);
        }
        self.undo_stack.push(self.items.clone());
        if let Some(item) = self.items.get_mut(instance_id) {
            item.placement = placement;
        }
        Ok(())
    }

    pub fn preview_tint(&mut self, instance_id: &str, tint: Tint) -> Result<(), SceneRefusal> {
        if !self.items.contains_key(instance_id) {
            return Err(SceneRefusal::UnknownInstance);
        }
        self.undo_stack.push(self.items.clone());
        if let Some(item) = self.items.get_mut(instance_id) {
            item.tint = tint;
        }
        Ok(())
    }

    /// Undo the most recent local draft modification without touching committed scene state.
    pub fn undo(&mut self) -> bool {
        if let Some(previous) = self.undo_stack.pop() {
            self.items = previous;
            true
        } else {
            false
        }
    }

    pub fn get(&self, instance_id: &str) -> Option<&DraftItem> {
        self.items.get(instance_id)
    }

    pub fn len(&self) -> usize {
        self.items.len()
    }

    pub fn is_empty(&self) -> bool {
        self.items.is_empty()
    }

    /// Commit only selected draft IDs into `region` of `scene`.
    pub fn commit_selected(
        &self,
        scene: &mut Scene,
        store: &mut AssetStore,
        author: Visitor,
        region: &str,
        selected_ids: &[&str],
        starting_op_id: u64,
    ) -> Result<Vec<SceneReceipt>, SceneRefusal> {
        validate_id(region)?;
        let mut receipts = Vec::with_capacity(selected_ids.len());
        let mut next_op = starting_op_id;
        for &id in selected_ids {
            let item = self.items.get(id).ok_or(SceneRefusal::UnknownInstance)?;
            let edit = SceneEdit {
                id: next_op,
                expected_revision: scene.revision(),
                action: SceneAction::Place {
                    instance_id: item.instance_id.clone(),
                    region: region.to_owned(),
                    asset_sha256: item.asset_sha256.clone(),
                    base_bounds_cm: item.base_bounds_cm,
                    placement: item.placement,
                    tint: item.tint,
                },
            };
            let receipt = scene.commit(author, edit, Some(store))?;
            receipts.push(receipt);
            next_op = next_op.saturating_add(1);
        }
        Ok(receipts)
    }
}

/// Authoritative persistent scene reducer independent of visual renderers.
#[derive(Debug, Default, Clone)]
pub struct Scene {
    history: Vec<SceneReceipt>,
    instances: BTreeMap<String, ObjectInstance>,
    instance_snapshots: BTreeMap<(String, u64), ObjectInstance>,
    asset_visibility: BTreeMap<String, AssetVisibility>,
}

impl Scene {
    pub fn revision(&self) -> u64 {
        self.history.len() as u64
    }

    pub fn history(&self) -> &[SceneReceipt] {
        &self.history
    }

    pub fn receipt(&self, author: Visitor, id: u64) -> Option<&SceneReceipt> {
        self.history
            .iter()
            .find(|r| r.author == author && r.edit.id == id)
    }

    pub fn instance_ids(&self) -> Vec<&str> {
        self.instances.keys().map(String::as_str).collect()
    }

    pub fn asset_visibility(&self, sha256: &str) -> AssetVisibility {
        self.asset_visibility
            .get(sha256)
            .copied()
            .unwrap_or(AssetVisibility::PrivateDraft)
    }

    /// Renderer-neutral inspection of an instance and its permitted actions.
    pub fn inspect(
        &self,
        visitor: Visitor,
        instance_id: &str,
        store: &AssetStore,
    ) -> Option<InstanceView> {
        let inst = self.instances.get(instance_id)?.clone();
        let collision_cm = inst.collision_cm();
        let mesh_available = matches!(
            store.resolve_mesh(&inst.asset_sha256, collision_cm),
            MeshResolution::Admitted(_)
        );
        let asset_visibility = self.asset_visibility(&inst.asset_sha256);
        let allowed_actions = if self.history.len() >= MAX_SCENE_EDITS {
            Vec::new()
        } else {
            match visitor {
                Visitor::Builder => {
                    vec![
                        "move",
                        "tint",
                        "upgrade_asset",
                        "copy",
                        "rollback",
                        "promote_asset",
                    ]
                }
                Visitor::Operator => vec!["move", "tint", "copy", "rollback"],
                Visitor::Observer => Vec::new(),
            }
        };
        Some(InstanceView {
            instance: inst,
            collision_cm,
            mesh_available,
            asset_visibility,
            allowed_actions,
        })
    }

    /// Validate a candidate edit and return its receipt without mutating state.
    pub fn preview(
        &self,
        author: Visitor,
        edit: &SceneEdit,
        store: Option<&AssetStore>,
    ) -> Result<SceneReceipt, SceneRefusal> {
        if let Some(existing) = self.receipt(author, edit.id) {
            return if &existing.edit == edit {
                Ok(existing.clone())
            } else {
                Err(SceneRefusal::ReusedId)
            };
        }
        if !SceneAction::permits(author, &edit.action) {
            return Err(SceneRefusal::Forbidden);
        }
        let actual_rev = self.revision();
        if edit.expected_revision != actual_rev {
            return Err(SceneRefusal::Conflict {
                expected: edit.expected_revision,
                actual: actual_rev,
            });
        }
        if self.history.len() >= MAX_SCENE_EDITS {
            return Err(SceneRefusal::Full);
        }

        let material_version = self.validate_action(&edit.action, store)?;
        Ok(SceneReceipt {
            author,
            edit: edit.clone(),
            revision: actual_rev + 1,
            material_version,
        })
    }

    /// Commit an edit atomically, returning its durable receipt.
    pub fn commit(
        &mut self,
        author: Visitor,
        edit: SceneEdit,
        store: Option<&mut AssetStore>,
    ) -> Result<SceneReceipt, SceneRefusal> {
        let receipt = self.preview(author, &edit, store.as_deref())?;
        if receipt.revision <= self.revision() {
            return Ok(receipt);
        }
        self.apply_verified(&receipt, store);
        self.history.push(receipt.clone());
        Ok(receipt)
    }

    fn validate_action(
        &self,
        action: &SceneAction,
        store: Option<&AssetStore>,
    ) -> Result<u32, SceneRefusal> {
        match action {
            SceneAction::Place {
                instance_id,
                region,
                asset_sha256,
                ..
            } => {
                validate_id(instance_id)?;
                validate_id(region)?;
                if !is_valid_sha256_hex(asset_sha256) {
                    return Err(SceneRefusal::InvalidHash);
                }
                if self.instances.contains_key(instance_id) {
                    return Err(SceneRefusal::AlreadyExists);
                }
                if let Some(st) = store
                    && st.get(asset_sha256).is_none()
                {
                    return Err(SceneRefusal::UnknownAsset);
                }
                Ok(1)
            }
            SceneAction::Move { instance_id, .. } => {
                let inst = self
                    .instances
                    .get(instance_id)
                    .ok_or(SceneRefusal::UnknownInstance)?;
                Ok(inst.material_version)
            }
            SceneAction::Tint { instance_id, .. } => {
                let inst = self
                    .instances
                    .get(instance_id)
                    .ok_or(SceneRefusal::UnknownInstance)?;
                Ok(inst.material_version.saturating_add(1))
            }
            SceneAction::UpgradeAsset {
                instance_id,
                asset_sha256,
                ..
            } => {
                if !is_valid_sha256_hex(asset_sha256) {
                    return Err(SceneRefusal::InvalidHash);
                }
                let inst = self
                    .instances
                    .get(instance_id)
                    .ok_or(SceneRefusal::UnknownInstance)?;
                if let Some(st) = store
                    && st.get(asset_sha256).is_none()
                {
                    return Err(SceneRefusal::UnknownAsset);
                }
                Ok(inst.material_version.saturating_add(1))
            }
            SceneAction::Copy {
                source_instance_id,
                new_instance_id,
                region,
                ..
            } => {
                validate_id(new_instance_id)?;
                validate_id(region)?;
                if self.instances.contains_key(new_instance_id) {
                    return Err(SceneRefusal::AlreadyExists);
                }
                let src = self
                    .instances
                    .get(source_instance_id)
                    .ok_or(SceneRefusal::UnknownInstance)?;
                Ok(src.material_version)
            }
            SceneAction::Rollback {
                instance_id,
                target_revision,
            } => {
                if !self.instances.contains_key(instance_id) {
                    return Err(SceneRefusal::UnknownInstance);
                }
                let snap = self
                    .instance_snapshots
                    .get(&(instance_id.clone(), *target_revision))
                    .ok_or(SceneRefusal::InvalidRevision)?;
                Ok(snap.material_version)
            }
            SceneAction::PromoteAsset { asset_sha256 } => {
                if !is_valid_sha256_hex(asset_sha256) {
                    return Err(SceneRefusal::InvalidHash);
                }
                let referenced = self
                    .instances
                    .values()
                    .any(|i| i.asset_sha256 == *asset_sha256);
                let in_store = store.is_some_and(|st| st.get(asset_sha256).is_some());
                if !referenced && !in_store {
                    return Err(SceneRefusal::UnknownAsset);
                }
                Ok(0)
            }
        }
    }

    fn apply_verified(&mut self, receipt: &SceneReceipt, store: Option<&mut AssetStore>) {
        match &receipt.edit.action {
            SceneAction::Place {
                instance_id,
                region,
                asset_sha256,
                base_bounds_cm,
                placement,
                tint,
            } => {
                let inst = ObjectInstance {
                    instance_id: instance_id.clone(),
                    region: region.clone(),
                    asset_sha256: asset_sha256.clone(),
                    material_version: receipt.material_version,
                    owner: receipt.author,
                    placement: *placement,
                    tint: *tint,
                    base_bounds_cm: *base_bounds_cm,
                    revision: receipt.revision,
                    last_author: receipt.author,
                    last_operation: receipt.edit.id,
                };
                self.instance_snapshots
                    .insert((instance_id.clone(), receipt.revision), inst.clone());
                self.instances.insert(instance_id.clone(), inst);
                let vis = self
                    .asset_visibility
                    .entry(asset_sha256.clone())
                    .or_insert(AssetVisibility::RegionCommitted);
                if *vis == AssetVisibility::PrivateDraft {
                    *vis = AssetVisibility::RegionCommitted;
                }
                if let Some(st) = store
                    && st
                        .get(asset_sha256)
                        .is_some_and(|s| s.visibility == AssetVisibility::PrivateDraft)
                {
                    let _ = st.set_visibility(asset_sha256, AssetVisibility::RegionCommitted);
                }
            }
            SceneAction::Move {
                instance_id,
                placement,
            } => {
                if let Some(inst) = self.instances.get_mut(instance_id) {
                    inst.placement = *placement;
                    inst.revision = receipt.revision;
                    inst.last_author = receipt.author;
                    inst.last_operation = receipt.edit.id;
                    self.instance_snapshots
                        .insert((instance_id.clone(), receipt.revision), inst.clone());
                }
            }
            SceneAction::Tint { instance_id, tint } => {
                if let Some(inst) = self.instances.get_mut(instance_id) {
                    inst.tint = *tint;
                    inst.material_version = receipt.material_version;
                    inst.revision = receipt.revision;
                    inst.last_author = receipt.author;
                    inst.last_operation = receipt.edit.id;
                    self.instance_snapshots
                        .insert((instance_id.clone(), receipt.revision), inst.clone());
                }
            }
            SceneAction::UpgradeAsset {
                instance_id,
                asset_sha256,
                base_bounds_cm,
            } => {
                if let Some(inst) = self.instances.get_mut(instance_id) {
                    inst.asset_sha256 = asset_sha256.clone();
                    inst.base_bounds_cm = *base_bounds_cm;
                    inst.material_version = receipt.material_version;
                    inst.revision = receipt.revision;
                    inst.last_author = receipt.author;
                    inst.last_operation = receipt.edit.id;
                    self.instance_snapshots
                        .insert((instance_id.clone(), receipt.revision), inst.clone());
                }
                let vis = self
                    .asset_visibility
                    .entry(asset_sha256.clone())
                    .or_insert(AssetVisibility::RegionCommitted);
                if *vis == AssetVisibility::PrivateDraft {
                    *vis = AssetVisibility::RegionCommitted;
                }
                if let Some(st) = store
                    && st
                        .get(asset_sha256)
                        .is_some_and(|s| s.visibility == AssetVisibility::PrivateDraft)
                {
                    let _ = st.set_visibility(asset_sha256, AssetVisibility::RegionCommitted);
                }
            }
            SceneAction::Copy {
                source_instance_id,
                new_instance_id,
                region,
                placement,
            } => {
                if let Some(src) = self.instances.get(source_instance_id).cloned() {
                    let copy = ObjectInstance {
                        instance_id: new_instance_id.clone(),
                        region: region.clone(),
                        asset_sha256: src.asset_sha256,
                        material_version: src.material_version,
                        owner: receipt.author,
                        placement: *placement,
                        tint: src.tint,
                        base_bounds_cm: src.base_bounds_cm,
                        revision: receipt.revision,
                        last_author: receipt.author,
                        last_operation: receipt.edit.id,
                    };
                    self.instance_snapshots
                        .insert((new_instance_id.clone(), receipt.revision), copy.clone());
                    self.instances.insert(new_instance_id.clone(), copy);
                }
            }
            SceneAction::Rollback {
                instance_id,
                target_revision,
            } => {
                if let Some(snap) = self
                    .instance_snapshots
                    .get(&(instance_id.clone(), *target_revision))
                    .cloned()
                {
                    let mut restored = snap;
                    restored.revision = receipt.revision;
                    restored.last_author = receipt.author;
                    restored.last_operation = receipt.edit.id;
                    self.instance_snapshots
                        .insert((instance_id.clone(), receipt.revision), restored.clone());
                    self.instances.insert(instance_id.clone(), restored);
                }
            }
            SceneAction::PromoteAsset { asset_sha256 } => {
                self.asset_visibility
                    .insert(asset_sha256.clone(), AssetVisibility::SharedPublic);
                if let Some(st) = store {
                    let _ = st.set_visibility(asset_sha256, AssetVisibility::SharedPublic);
                }
            }
        }
    }

    /// Save scene history to a new checkpoint file without overwriting prior checkpoints.
    pub fn save(&self, path: &Path) -> io::Result<()> {
        let mut out = Vec::new();
        out.extend_from_slice(WORLD_MAGIC);
        out.extend_from_slice(&(self.history.len() as u64).to_le_bytes());
        for rec in &self.history {
            encode_receipt(rec, &mut out);
        }
        let mut file = OpenOptions::new().write(true).create_new(true).open(path)?;
        file.write_all(&out)?;
        file.sync_all()
    }

    /// Restore scene state by replaying and re-validating every persisted receipt.
    pub fn restore(path: &Path) -> io::Result<Self> {
        let meta = fs::symlink_metadata(path)?;
        if meta.file_type().is_symlink() || !meta.is_file() {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "checkpoint must be a regular non-symlink file",
            ));
        }
        if meta.len() > MAX_CHECKPOINT_BYTES {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "checkpoint exceeds size limit",
            ));
        }
        let mut bytes = Vec::with_capacity(meta.len() as usize);
        fs::File::open(path)?
            .take(MAX_CHECKPOINT_BYTES + 1)
            .read_to_end(&mut bytes)?;
        if bytes.len() as u64 > MAX_CHECKPOINT_BYTES {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "checkpoint exceeds size limit",
            ));
        }
        Self::restore_from_bytes(&bytes)
    }

    pub fn restore_from_bytes(bytes: &[u8]) -> io::Result<Self> {
        let mut cur = CursorReader::new(bytes);
        let magic = cur.read_bytes(8)?;
        if magic != WORLD_MAGIC {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "invalid world-v1 header",
            ));
        }
        let count = cur.read_u64()? as usize;
        if count > MAX_SCENE_EDITS {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "checkpoint edit count exceeds limit",
            ));
        }
        let mut scene = Self::default();
        for _ in 0..count {
            let (author, edit) = decode_receipt_entry(&mut cur)?;
            scene.commit(author, edit, None).map_err(|refusal| {
                io::Error::new(
                    io::ErrorKind::InvalidData,
                    format!("invalid checkpoint history entry: {refusal}"),
                )
            })?;
        }
        if !cur.is_eof() {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "unexpected trailing bytes in checkpoint",
            ));
        }
        Ok(scene)
    }

    /// Handle one whitespace-separated structured command line, returning JSON.
    ///
    /// Commands (renderer-neutral, no scripts, no URLs, no host credentials):
    /// - `inspect <role> <instance_id>`
    /// - `receipt <role> <op_id>`
    /// - `move <role> <instance_id> <op_id> <expected_rev> <dx> <dy> <dz> <yaw_tenths>`
    /// - `tint <role> <instance_id> <op_id> <expected_rev> <r> <g> <b>`
    /// - `preview_move <role> <instance_id> <op_id> <expected_rev> <dx> <dy> <dz> <yaw_tenths>`
    /// - `preview_tint <role> <instance_id> <op_id> <expected_rev> <r> <g> <b>`
    /// - `copy <role> <src_id> <new_id> <region> <op_id> <expected_rev> <dx> <dy> <dz> <yaw_tenths>`
    /// - `rollback <role> <instance_id> <target_rev> <op_id> <expected_rev>`
    /// - `promote <role> <asset_sha256> <op_id> <expected_rev>`
    /// - `store_stats`
    pub fn handle_command(&mut self, store: &mut AssetStore, line: &str) -> String {
        let parts: Vec<&str> = line.split_whitespace().collect();
        match self.dispatch_command(store, &parts) {
            Ok(payload) => payload,
            Err(err) => format!(
                r#"{{"schema":1,"ok":false,"error":"{}"}}"#,
                escape_json(&err)
            ),
        }
    }

    fn dispatch_command(
        &mut self,
        store: &mut AssetStore,
        parts: &[&str],
    ) -> Result<String, String> {
        match parts {
            ["inspect", role, instance_id] => {
                let visitor = parse_role(role)?;
                let view = self
                    .inspect(visitor, instance_id, store)
                    .ok_or_else(|| "unknown instance".to_owned())?;
                Ok(view.json())
            }
            ["receipt", role, op_id] => {
                let visitor = parse_role(role)?;
                let id: u64 = op_id.parse().map_err(|_| "invalid op_id".to_owned())?;
                let rec = self
                    .receipt(visitor, id)
                    .ok_or_else(|| "unknown receipt".to_owned())?;
                Ok(rec.json())
            }
            [
                "move" | "preview_move",
                role,
                instance_id,
                op_id,
                exp,
                dx,
                dy,
                dz,
                yaw,
            ] => {
                let visitor = parse_role(role)?;
                let edit = SceneEdit {
                    id: op_id.parse().map_err(|_| "invalid op_id".to_owned())?,
                    expected_revision: exp
                        .parse()
                        .map_err(|_| "invalid expected_revision".to_owned())?,
                    action: SceneAction::Move {
                        instance_id: (*instance_id).to_owned(),
                        placement: Placement {
                            offset_cm: [
                                dx.parse().map_err(|_| "invalid dx".to_owned())?,
                                dy.parse().map_err(|_| "invalid dy".to_owned())?,
                                dz.parse().map_err(|_| "invalid dz".to_owned())?,
                            ],
                            yaw_deg_tenths: yaw.parse().map_err(|_| "invalid yaw".to_owned())?,
                        },
                    },
                };
                let rec = if parts[0] == "preview_move" {
                    self.preview(visitor, &edit, Some(store))
                } else {
                    self.commit(visitor, edit, Some(store))
                }
                .map_err(|e| e.to_string())?;
                Ok(rec.json())
            }
            [
                "tint" | "preview_tint",
                role,
                instance_id,
                op_id,
                exp,
                r,
                g,
                b,
            ] => {
                let visitor = parse_role(role)?;
                let edit = SceneEdit {
                    id: op_id.parse().map_err(|_| "invalid op_id".to_owned())?,
                    expected_revision: exp
                        .parse()
                        .map_err(|_| "invalid expected_revision".to_owned())?,
                    action: SceneAction::Tint {
                        instance_id: (*instance_id).to_owned(),
                        tint: Tint {
                            rgb: [
                                r.parse().map_err(|_| "invalid r".to_owned())?,
                                g.parse().map_err(|_| "invalid g".to_owned())?,
                                b.parse().map_err(|_| "invalid b".to_owned())?,
                            ],
                        },
                    },
                };
                let rec = if parts[0] == "preview_tint" {
                    self.preview(visitor, &edit, Some(store))
                } else {
                    self.commit(visitor, edit, Some(store))
                }
                .map_err(|e| e.to_string())?;
                Ok(rec.json())
            }
            ["copy", role, src, dst, region, op_id, exp, dx, dy, dz, yaw] => {
                let visitor = parse_role(role)?;
                let edit = SceneEdit {
                    id: op_id.parse().map_err(|_| "invalid op_id".to_owned())?,
                    expected_revision: exp
                        .parse()
                        .map_err(|_| "invalid expected_revision".to_owned())?,
                    action: SceneAction::Copy {
                        source_instance_id: (*src).to_owned(),
                        new_instance_id: (*dst).to_owned(),
                        region: (*region).to_owned(),
                        placement: Placement {
                            offset_cm: [
                                dx.parse().map_err(|_| "invalid dx".to_owned())?,
                                dy.parse().map_err(|_| "invalid dy".to_owned())?,
                                dz.parse().map_err(|_| "invalid dz".to_owned())?,
                            ],
                            yaw_deg_tenths: yaw.parse().map_err(|_| "invalid yaw".to_owned())?,
                        },
                    },
                };
                let rec = self
                    .commit(visitor, edit, Some(store))
                    .map_err(|e| e.to_string())?;
                Ok(rec.json())
            }
            ["rollback", role, instance_id, target_rev, op_id, exp] => {
                let visitor = parse_role(role)?;
                let edit = SceneEdit {
                    id: op_id.parse().map_err(|_| "invalid op_id".to_owned())?,
                    expected_revision: exp
                        .parse()
                        .map_err(|_| "invalid expected_revision".to_owned())?,
                    action: SceneAction::Rollback {
                        instance_id: (*instance_id).to_owned(),
                        target_revision: target_rev
                            .parse()
                            .map_err(|_| "invalid target_rev".to_owned())?,
                    },
                };
                let rec = self
                    .commit(visitor, edit, Some(store))
                    .map_err(|e| e.to_string())?;
                Ok(rec.json())
            }
            ["promote", role, sha256, op_id, exp] => {
                let visitor = parse_role(role)?;
                let edit = SceneEdit {
                    id: op_id.parse().map_err(|_| "invalid op_id".to_owned())?,
                    expected_revision: exp
                        .parse()
                        .map_err(|_| "invalid expected_revision".to_owned())?,
                    action: SceneAction::PromoteAsset {
                        asset_sha256: (*sha256).to_owned(),
                    },
                };
                let rec = self
                    .commit(visitor, edit, Some(store))
                    .map_err(|e| e.to_string())?;
                Ok(rec.json())
            }
            ["store_stats"] => Ok(store.stats_json()),
            _ => Err("unsupported command".to_owned()),
        }
    }
}

fn role_str(visitor: Visitor) -> &'static str {
    match visitor {
        Visitor::Builder => "builder",
        Visitor::Operator => "operator",
        Visitor::Observer => "observer",
    }
}

fn parse_role(role: &str) -> Result<Visitor, String> {
    match role {
        "builder" => Ok(Visitor::Builder),
        "operator" => Ok(Visitor::Operator),
        "observer" => Ok(Visitor::Observer),
        _ => Err("invalid role".to_owned()),
    }
}

fn validate_id(id: &str) -> Result<(), SceneRefusal> {
    if id.is_empty()
        || id.len() > MAX_ID_LEN
        || id.starts_with('/')
        || id.ends_with('/')
        || id.contains("..")
        || id.contains("//")
        || !id.bytes().all(|b| {
            b.is_ascii_lowercase() || b.is_ascii_digit() || matches!(b, b'/' | b'-' | b'_')
        })
    {
        return Err(SceneRefusal::InvalidIdentifier);
    }
    Ok(())
}

fn is_valid_sha256_hex(s: &str) -> bool {
    s.len() == 64 && s.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
}

fn escape_json(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for ch in s.chars() {
        match ch {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if c.is_control() => {}
            c => out.push(c),
        }
    }
    out
}

fn write_str(buf: &mut Vec<u8>, s: &str) {
    buf.extend_from_slice(&(s.len() as u16).to_le_bytes());
    buf.extend_from_slice(s.as_bytes());
}

fn write_bounds(buf: &mut Vec<u8>, b: Bounds) {
    for v in b.min {
        buf.extend_from_slice(&v.to_le_bytes());
    }
    for v in b.max {
        buf.extend_from_slice(&v.to_le_bytes());
    }
}

fn write_placement(buf: &mut Vec<u8>, p: Placement) {
    for v in p.offset_cm {
        buf.extend_from_slice(&v.to_le_bytes());
    }
    buf.extend_from_slice(&p.yaw_deg_tenths.to_le_bytes());
}

fn encode_receipt(rec: &SceneReceipt, buf: &mut Vec<u8>) {
    buf.push(match rec.author {
        Visitor::Builder => 1,
        Visitor::Operator => 2,
        Visitor::Observer => 3,
    });
    buf.extend_from_slice(&rec.edit.id.to_le_bytes());
    buf.extend_from_slice(&rec.edit.expected_revision.to_le_bytes());
    match &rec.edit.action {
        SceneAction::Place {
            instance_id,
            region,
            asset_sha256,
            base_bounds_cm,
            placement,
            tint,
        } => {
            buf.push(1);
            write_str(buf, instance_id);
            write_str(buf, region);
            write_str(buf, asset_sha256);
            write_bounds(buf, *base_bounds_cm);
            write_placement(buf, *placement);
            buf.extend_from_slice(&tint.rgb);
        }
        SceneAction::Move {
            instance_id,
            placement,
        } => {
            buf.push(2);
            write_str(buf, instance_id);
            write_placement(buf, *placement);
        }
        SceneAction::Tint { instance_id, tint } => {
            buf.push(3);
            write_str(buf, instance_id);
            buf.extend_from_slice(&tint.rgb);
        }
        SceneAction::UpgradeAsset {
            instance_id,
            asset_sha256,
            base_bounds_cm,
        } => {
            buf.push(4);
            write_str(buf, instance_id);
            write_str(buf, asset_sha256);
            write_bounds(buf, *base_bounds_cm);
        }
        SceneAction::Copy {
            source_instance_id,
            new_instance_id,
            region,
            placement,
        } => {
            buf.push(5);
            write_str(buf, source_instance_id);
            write_str(buf, new_instance_id);
            write_str(buf, region);
            write_placement(buf, *placement);
        }
        SceneAction::Rollback {
            instance_id,
            target_revision,
        } => {
            buf.push(6);
            write_str(buf, instance_id);
            buf.extend_from_slice(&target_revision.to_le_bytes());
        }
        SceneAction::PromoteAsset { asset_sha256 } => {
            buf.push(7);
            write_str(buf, asset_sha256);
        }
    }
}

struct CursorReader<'a> {
    data: &'a [u8],
    pos: usize,
}

impl<'a> CursorReader<'a> {
    fn new(data: &'a [u8]) -> Self {
        Self { data, pos: 0 }
    }

    fn is_eof(&self) -> bool {
        self.pos == self.data.len()
    }

    fn read_bytes(&mut self, n: usize) -> io::Result<&'a [u8]> {
        let end = self
            .pos
            .checked_add(n)
            .filter(|&e| e <= self.data.len())
            .ok_or_else(|| io::Error::new(io::ErrorKind::UnexpectedEof, "truncated checkpoint"))?;
        let slice = &self.data[self.pos..end];
        self.pos = end;
        Ok(slice)
    }

    fn read_u8(&mut self) -> io::Result<u8> {
        Ok(self.read_bytes(1)?[0])
    }

    fn read_u16(&mut self) -> io::Result<u16> {
        let mut arr = [0u8; 2];
        arr.copy_from_slice(self.read_bytes(2)?);
        Ok(u16::from_le_bytes(arr))
    }

    fn read_u64(&mut self) -> io::Result<u64> {
        let mut arr = [0u8; 8];
        arr.copy_from_slice(self.read_bytes(8)?);
        Ok(u64::from_le_bytes(arr))
    }

    fn read_i32(&mut self) -> io::Result<i32> {
        let mut arr = [0u8; 4];
        arr.copy_from_slice(self.read_bytes(4)?);
        Ok(i32::from_le_bytes(arr))
    }

    fn read_str(&mut self) -> io::Result<String> {
        let len = self.read_u16()? as usize;
        if len > 128 {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "checkpoint string field exceeds limit",
            ));
        }
        let raw = self.read_bytes(len)?;
        std::str::from_utf8(raw)
            .map(str::to_owned)
            .map_err(|_| io::Error::new(io::ErrorKind::InvalidData, "invalid utf8 in checkpoint"))
    }

    fn read_bounds(&mut self) -> io::Result<Bounds> {
        Ok(Bounds {
            min: [self.read_i32()?, self.read_i32()?, self.read_i32()?],
            max: [self.read_i32()?, self.read_i32()?, self.read_i32()?],
        })
    }

    fn read_placement(&mut self) -> io::Result<Placement> {
        Ok(Placement {
            offset_cm: [self.read_i32()?, self.read_i32()?, self.read_i32()?],
            yaw_deg_tenths: self.read_i32()?,
        })
    }

    fn read_tint(&mut self) -> io::Result<Tint> {
        let b = self.read_bytes(3)?;
        Ok(Tint {
            rgb: [b[0], b[1], b[2]],
        })
    }
}

fn decode_receipt_entry(cur: &mut CursorReader<'_>) -> io::Result<(Visitor, SceneEdit)> {
    let author = match cur.read_u8()? {
        1 => Visitor::Builder,
        2 => Visitor::Operator,
        3 => Visitor::Observer,
        _ => {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "invalid author tag in checkpoint",
            ));
        }
    };
    let id = cur.read_u64()?;
    let expected_revision = cur.read_u64()?;
    let action = match cur.read_u8()? {
        1 => SceneAction::Place {
            instance_id: cur.read_str()?,
            region: cur.read_str()?,
            asset_sha256: cur.read_str()?,
            base_bounds_cm: cur.read_bounds()?,
            placement: cur.read_placement()?,
            tint: cur.read_tint()?,
        },
        2 => SceneAction::Move {
            instance_id: cur.read_str()?,
            placement: cur.read_placement()?,
        },
        3 => SceneAction::Tint {
            instance_id: cur.read_str()?,
            tint: cur.read_tint()?,
        },
        4 => SceneAction::UpgradeAsset {
            instance_id: cur.read_str()?,
            asset_sha256: cur.read_str()?,
            base_bounds_cm: cur.read_bounds()?,
        },
        5 => SceneAction::Copy {
            source_instance_id: cur.read_str()?,
            new_instance_id: cur.read_str()?,
            region: cur.read_str()?,
            placement: cur.read_placement()?,
        },
        6 => SceneAction::Rollback {
            instance_id: cur.read_str()?,
            target_revision: cur.read_u64()?,
        },
        7 => SceneAction::PromoteAsset {
            asset_sha256: cur.read_str()?,
        },
        _ => {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "invalid action tag in checkpoint",
            ));
        }
    };
    Ok((
        author,
        SceneEdit {
            id,
            expected_revision,
            action,
        },
    ))
}
