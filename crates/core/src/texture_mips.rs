//! Authenticated, independently readable RGBA8 mip pages.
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
