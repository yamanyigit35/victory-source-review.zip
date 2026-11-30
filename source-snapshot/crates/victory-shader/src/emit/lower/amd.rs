//! AMD RDNA4 size-query handle fix.
//! A buffer's size query must not share the uniform heap handle used by
//! the buffer's loads. Keep the raw twin index and mark only this handle
//! non-uniform; it is not counted as a genuinely per-lane handle.

use super::super::bitcode::V;
use super::{Lower, Site, Source, Why};

impl Lower<'_> {
    /// Makes the handle used by a descriptor's buffer-size query.
    ///
    /// For a uniform buffer descriptor, create a separate non-uniform
    /// handle using the same (possibly raw-twin) heap index. A descriptor
    /// loaded per lane already has its own non-uniform handle.
    pub(super) fn size_view_handle(
        &mut self,
        site: Site,
        first: u8,
        src: &Source,
        props: (u32, u32),
        buffer: bool,
    ) -> Result<V, Why> {
        if !buffer || self.x.res.waterfall.loads.contains(&site) {
            return self.handle(site, src, false, props);
        }

        let index = self.heap_index(site, first, false)?;
        let (index, bounded) = self.raw_twin(src, index, false, props);

        let h = self.s.heap_handle_at(
            self.cur,
            index,
            false,
            true,
            props,
            bounded,
        );

        // The index is uniform across the wave. The non-uniform flag is
        // required by AMD's compiler, but this is not a per-lane handle.
        self.s.nonuniform_handles -= 1;

        Ok(h)
    }
}