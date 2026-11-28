//! Authenticated, independently readable RGBA8 mip pages.
use std::sync::Arc;
pub const MAX_MIP_BYTES: u64 = 16 * 1024 * 1024;
pub const MAX_MIPS: usize = 12;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MipError {
    Layout,
    Budget,
    Checksum,
    MissingBase,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct MipDescriptor {
    pub offset: u64,
    pub hash: [u8; 32],
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MipLayout {
    size: [u32; 2],
    descriptors: Box<[MipDescriptor]>,
}

impl MipLayout {
    /// Level zero is finest. The final supplied level is the pinned fallback.
    pub fn new(
        size: [u32; 2],
        descriptors: &[MipDescriptor],
        file_bytes: u64,
    ) -> Result<Self, MipError> {
        if size.contains(&0)
            || u64::from(size[0]) * u64::from(size[1]) > MAX_MIP_BYTES / 4
            || descriptors.is_empty()
            || descriptors.len() > MAX_MIPS
            || descriptors.len() > (size[0].max(size[1]).ilog2() + 1) as usize
        {
            return Err(MipError::Layout);
        }
        let mut end = 0;
        for (level, descriptor) in descriptors.iter().enumerate() {
            if descriptor.offset < end {
                return Err(MipError::Layout);
            }
            let [width, height] = size.map(|n| (n >> level).max(1));
            end = descriptor
                .offset
                .checked_add(u64::from(width) * u64::from(height) * 4)
                .filter(|&end| end <= file_bytes)
                .ok_or(MipError::Layout)?;
        }
        Ok(Self {
            size,
            descriptors: descriptors.into(),
        })
    }

    pub fn count(&self) -> usize {
        self.descriptors.len()
    }
    pub fn descriptor(&self, level: usize) -> Option<MipDescriptor> {
        self.descriptors.get(level).copied()
    }
    pub fn size(&self, level: usize) -> Option<[u32; 2]> {
        self.descriptor(level)?;
        Some(self.size.map(|n| (n >> level).max(1)))
    }
    pub fn bytes(&self, level: usize) -> Option<u64> {
        let [width, height] = self.size(level)?;
        Some(u64::from(width) * u64::from(height) * 4)
    }
    pub fn validate(&self, level: usize, bytes: &[u8]) -> Result<(), MipError> {
        let descriptor = self.descriptor(level).ok_or(MipError::Layout)?;
        if self.bytes(level) != Some(bytes.len() as u64) {
            return Err(MipError::Layout);
        }
        if crate::asset_pages::page_hash(bytes) != descriptor.hash {
            return Err(MipError::Checksum);
        }
        Ok(())
    }
}

/// The coarse page is embedded in the checkpoint. Detail lives in a document-local sidecar.
#[derive(Clone, Debug, PartialEq)]
pub struct TextureMaterial {
    pub source: [u8; 32],
    pub layout: MipLayout,
    pub coarse: Vec<u8>,
}

#[derive(Clone, Copy, Debug, PartialEq, bytemuck::Pod, bytemuck::Zeroable)]
#[repr(C)]
pub struct TexturedVertex {
    pub position: [f32; 3],
    pub uv: [f32; 2],
}

#[derive(Clone, Debug, PartialEq)]
pub struct TexturedMesh {
    pub material: usize,
    pub vertices: Arc<[TexturedVertex]>,
    pub indices: Arc<[u32]>,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct TextureScene {
    pub materials: Vec<Arc<TextureMaterial>>,
    pub meshes: Vec<Arc<TexturedMesh>>,
}

impl TextureMaterial {
    fn validate(&self) -> Result<(), MipError> {
        self.layout.validate(self.layout.count() - 1, &self.coarse)
    }
}

impl TexturedMesh {
    fn validate(&self, materials: usize) -> Result<(), MipError> {
        if self.material >= materials
            || self.vertices.is_empty()
            || self.indices.is_empty()
            || !self.indices.len().is_multiple_of(3)
            || self
                .indices
                .iter()
                .any(|&i| i as usize >= self.vertices.len())
            || self
                .vertices
                .iter()
                .any(|v| v.position.iter().chain(&v.uv).any(|v| !v.is_finite()))
        {
            return Err(MipError::Layout);
        }
        Ok(())
    }
}

impl TextureScene {
    pub(crate) fn same_content(&self, other: &Self) -> bool {
        fn same_entries<T: PartialEq>(a: &[Arc<T>], b: &[Arc<T>]) -> bool {
            a.len() == b.len() && a.iter().zip(b).all(|(a, b)| Arc::ptr_eq(a, b) || a == b)
        }
        same_entries(&self.materials, &other.materials) && same_entries(&self.meshes, &other.meshes)
    }

    fn validate_budget(&self) -> Result<(), MipError> {
        if self.materials.len() > 256 || self.meshes.len() > 4096 {
            return Err(MipError::Budget);
        }
        let bytes = self
            .materials
            .iter()
            .map(|m| m.coarse.len())
            .chain(self.meshes.iter().map(|mesh| {
                std::mem::size_of_val(&*mesh.vertices)
                    .saturating_add(std::mem::size_of_val(&*mesh.indices))
            }))
            .fold(0usize, usize::saturating_add);
        if bytes > 16 << 20 {
            return Err(MipError::Budget);
        }
        Ok(())
    }

    pub(crate) fn validate(&self) -> Result<(), MipError> {
        self.validate_budget()?;
        for material in &self.materials {
            material.validate()?;
        }
        for mesh in &self.meshes {
            mesh.validate(self.materials.len())?;
        }
        Ok(())
    }
}

/// Encode a complete material/UV replacement as a Document commit payload.
/// Send it through the normal request/session protocol to persist the edit and deduplicate retries.
pub fn texture_scene_command(scene: &TextureScene) -> Result<Vec<u8>, MipError> {
    scene.validate()?;
    Ok(crate::checkpoint::encode_texture_command(scene))
}

/// An individual edit addresses an index at the request's expected Document revision.
#[derive(Clone, Debug)]
pub enum TextureEdit {
    InsertMaterial(usize, Arc<TextureMaterial>),
    ReplaceMaterial(usize, Arc<TextureMaterial>),
    RemoveMaterial(usize),
    InsertMesh(usize, Arc<TexturedMesh>),
    ReplaceMesh(usize, Arc<TexturedMesh>),
    RemoveMesh(usize),
}

impl TextureEdit {
    pub fn command(&self) -> Vec<u8> {
        crate::checkpoint::encode_texture_delta(self)
    }

    pub(crate) fn apply(self, scene: &mut TextureScene) -> Result<Self, MipError> {
        use TextureEdit::*;
        fn insert<T>(items: &mut Vec<T>, index: usize, value: T) -> Result<(), MipError> {
            if index > items.len() {
                return Err(MipError::Layout);
            }
            items.insert(index, value);
            Ok(())
        }
        fn replace<T>(items: &mut [T], index: usize, value: T) -> Result<T, MipError> {
            Ok(std::mem::replace(
                items.get_mut(index).ok_or(MipError::Layout)?,
                value,
            ))
        }
        fn remove<T>(items: &mut Vec<T>, index: usize) -> Result<T, MipError> {
            if index >= items.len() {
                return Err(MipError::Layout);
            }
            Ok(items.remove(index))
        }
        match &self {
            InsertMaterial(_, m) | ReplaceMaterial(_, m) => m.validate()?,
            InsertMesh(_, m) | ReplaceMesh(_, m) => m.validate(scene.materials.len())?,
            _ => {}
        }
        let inverse = match self {
            InsertMaterial(index, material) => {
                insert(&mut scene.materials, index, material)?;
                for mesh in &mut scene.meshes {
                    if mesh.material >= index {
                        Arc::make_mut(mesh).material += 1;
                    }
                }
                RemoveMaterial(index)
            }
            ReplaceMaterial(index, material) => {
                ReplaceMaterial(index, replace(&mut scene.materials, index, material)?)
            }
            RemoveMaterial(index) => {
                if scene.meshes.iter().any(|mesh| mesh.material == index) {
                    return Err(MipError::Layout);
                }
                let material = remove(&mut scene.materials, index)?;
                for mesh in &mut scene.meshes {
                    if mesh.material > index {
                        Arc::make_mut(mesh).material -= 1;
                    }
                }
                InsertMaterial(index, material)
            }
            InsertMesh(index, mesh) => {
                insert(&mut scene.meshes, index, mesh)?;
                RemoveMesh(index)
            }
            ReplaceMesh(index, mesh) => {
                ReplaceMesh(index, replace(&mut scene.meshes, index, mesh)?)
            }
            RemoveMesh(index) => InsertMesh(index, remove(&mut scene.meshes, index)?),
        };
        scene.validate_budget()?;
        Ok(inverse)
    }
}
