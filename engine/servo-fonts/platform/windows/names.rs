//! Added for Sanderling: the names that fonts have in Windows.

use dwrote::FontCollection;

/// The families of this computer are listed by their names in its language: in Chinese, SimSun is
/// "宋体" and Microsoft YaHei "微软雅黑". Web pages mostly use the English names, and may use any
/// other. This finds the name in the list for each of them.
pub(crate) fn listed_name(name: &str) -> Option<String> {
    FontCollection::system()
        .font_family_by_name(name)
        .ok()??
        .family_name()
        .ok()
}
