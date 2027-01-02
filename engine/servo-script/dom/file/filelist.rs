/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/. */

use dom_struct::dom_struct;
use js::context::{JSContext, NoGC};
use script_bindings::cell::DomRefCell;
use script_bindings::reflector::{Reflector, reflect_dom_object};
use script_bindings::serializable::Serializable;
use script_bindings::structuredclone::StructuredData;
use servo_base::id::{FileListId, FileListIndex};
use servo_constellation_traits::SerializableFileList;

use crate::dom::bindings::codegen::Bindings::FileListBinding::FileListMethods;
use crate::dom::bindings::root::{Dom, DomRoot};
use crate::dom::file::File;
use crate::dom::globalscope::GlobalScope;
use crate::dom::window::Window;

// https://w3c.github.io/FileAPI/#dfn-filelist
#[dom_struct]
pub(crate) struct FileList {
    reflector_: Reflector,
    list: DomRefCell<Vec<Dom<File>>>,
}

impl FileList {
    #[cfg_attr(crown, expect(crown::unrooted_must_root))]
    fn new_inherited(files: Vec<Dom<File>>) -> FileList {
        FileList {
            reflector_: Reflector::new(),
            list: DomRefCell::new(files),
        }
    }

    pub(crate) fn new(
        cx: &mut JSContext,
        window: &Window,
        files: Vec<DomRoot<File>>,
    ) -> DomRoot<FileList> {
        reflect_dom_object(
            cx,
            Box::new(FileList::new_inherited(
                files.iter().map(|r| Dom::from_ref(&**r)).collect(),
            )),
            window,
        )
    }

    pub(crate) fn new_in_global(
        cx: &mut JSContext,
        global: &GlobalScope,
        files: Vec<DomRoot<File>>,
    ) -> DomRoot<FileList> {
        reflect_dom_object(
            cx,
            Box::new(FileList::new_inherited(
                files.iter().map(|r| Dom::from_ref(&**r)).collect(),
            )),
            global,
        )
    }

    pub(crate) fn files(&self) -> Vec<DomRoot<File>> {
        self.list
            .borrow()
            .iter()
            .map(|file| file.as_rooted())
            .collect()
    }

    /// Added for Sanderling: `dataTransfer.files` is always the same object, with what is dragged now.
    pub(crate) fn set_files(&self, no_gc: &NoGC, files: Vec<DomRoot<File>>) {
        *self.list.safe_borrow_mut(no_gc) =
            files.iter().map(|file| Dom::from_ref(&**file)).collect();
    }
}

impl Serializable<crate::DomTypeHolder> for FileList {
    type Index = FileListIndex;
    type Data = SerializableFileList;

    /// <https://html.spec.whatwg.org/multipage/#serialization-steps>
    fn serialize(&self, no_gc: &NoGC) -> Result<(FileListId, SerializableFileList), ()> {
        let files = self
            .files()
            .iter()
            .map(|file| file.serialized_data(no_gc))
            .collect::<Result<Vec<_>, _>>()?;
        Ok((FileListId::new(), SerializableFileList { files }))
    }

    /// <https://html.spec.whatwg.org/multipage/#deserialization-steps>
    fn deserialize(
        cx: &mut JSContext,
        owner: &GlobalScope,
        serialized: SerializableFileList,
    ) -> Result<DomRoot<Self>, ()> {
        let files = serialized
            .files
            .into_iter()
            .map(|file| File::deserialize(cx, owner, file))
            .collect::<Result<Vec<_>, _>>()?;
        Ok(FileList::new_in_global(cx, owner, files))
    }

    fn serialized_storage<'a>(
        reader: StructuredData<'a, '_>,
    ) -> &'a mut Option<rustc_hash::FxHashMap<FileListId, Self::Data>> {
        match reader {
            StructuredData::Reader(r) => &mut r.file_lists,
            StructuredData::Writer(w) => &mut w.file_lists,
        }
    }
}

impl FileListMethods<crate::DomTypeHolder> for FileList {
    /// <https://w3c.github.io/FileAPI/#dfn-length>
    fn Length(&self) -> u32 {
        self.list.borrow().len() as u32
    }

    /// <https://w3c.github.io/FileAPI/#dfn-item>
    fn Item(&self, index: u32) -> Option<DomRoot<File>> {
        self.list
            .borrow()
            .get(index as usize)
            .map(|file| file.as_rooted())
    }

    // check-tidy: no specs after this line
    fn IndexedGetter(&self, index: u32) -> Option<DomRoot<File>> {
        self.Item(index)
    }
}
