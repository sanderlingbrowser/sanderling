/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/. */

use std::cell::Cell;
use std::sync::Arc;

use bytes::Bytes;
use dom_struct::dom_struct;
use euclid::default::Size2D;
use js::context::JSContext;
use js::conversions::ToJSValConvertible;
use js::jsapi::HandleValueArray;
use js::jsval::{DoubleValue, NullValue, ObjectValue, UndefinedValue};
use js::realm::CurrentRealm;
use js::rust::wrappers2::JS_CallFunctionValue;
use pixels::{Snapshot, SnapshotAlphaMode, SnapshotPixelFormat};
use sanderling_pdf::{Picture, Problem, View, Worker};
use script_bindings::reflector::{DomObject, Reflector, reflect_dom_object};
use script_bindings::settings_stack::run_a_script;
use servo_constellation_traits::BlobImpl;

use crate::dom::bindings::codegen::Bindings::PdfFileBinding::PdfFileMethods;
use crate::dom::bindings::error::report_pending_exception;
use crate::dom::bindings::refcounted::{Trusted, TrustedPromise};
use crate::dom::bindings::reflector::DomGlobal;
use crate::dom::bindings::root::DomRoot;
use crate::dom::bindings::str::DOMString;
use crate::dom::blob::Blob;
use crate::dom::document::Document;
use crate::dom::globalscope::GlobalScope;
use crate::dom::imagebitmap::ImageBitmap;
use crate::dom::promise::{Promise, RootedPromise};
use crate::realms::enter_auto_realm;

pub(crate) const VIEWER_PAGE: &str = include_str!("viewer.html");
pub(crate) const PAGE_WITHOUT_SCRIPTS: &str = include_str!("no_scripts.html");
const VIEWER_SCRIPT: &str = include_str!("viewer.js");

/// What the server says about a file.
#[derive(Default)]
pub(crate) struct FileDetails {
    /// The `Content-Disposition` header, which can have a name.
    pub(crate) disposition: Option<String>,
    pub(crate) length: Option<u64>,
}

/// Added for Sanderling: a PDF file that is shown. It is read and drawn by a thread of its own in
/// this process, which is locked in.
#[dom_struct]
pub(crate) struct PdfFile {
    reflector_: Reflector,
    received: Cell<u64>,
    #[no_trace]
    #[ignore_malloc_size_of = "belongs to another thread"]
    worker: Worker,
}

impl PdfFile {
    pub(crate) fn new(cx: &mut JSContext, global: &GlobalScope) -> DomRoot<PdfFile> {
        reflect_dom_object(
            cx,
            Box::new(PdfFile {
                reflector_: Reflector::new(),
                received: Cell::new(0),
                worker: Worker::start(),
            }),
            global,
        )
    }

    /// The next part of the file.
    pub(crate) fn add(&self, bytes: Bytes) {
        self.received.set(self.received.get() + bytes.len() as u64);
        self.worker.add(bytes);
    }

    pub(crate) fn end(&self) {
        self.worker.end();
    }

    /// Runs the script of the viewer, which alone gets this file.
    #[expect(unsafe_code)]
    pub(crate) fn show(&self, cx: &mut JSContext, document: &Document, details: FileDetails) {
        let global = document.window().as_global_scope();
        let mut realm = enter_auto_realm(cx, document);
        let realm = &mut realm.current_realm();
        rooted!(&in(realm) let mut viewer = UndefinedValue());
        let compiled = global.evaluate_js_on_global(
            realm,
            VIEWER_SCRIPT.into(),
            "PDF viewer",
            None,
            Some(viewer.handle_mut()),
        );
        if compiled.is_err() {
            return;
        }
        rooted!(&in(realm) let mut disposition = NullValue());
        if let Some(text) = details.disposition {
            DOMString::from(text).to_jsval(realm, disposition.handle_mut());
        }
        rooted_vec!(let mut arguments);
        arguments.push(ObjectValue(self.reflector().get_jsobject().get()));
        arguments.push(disposition.get());
        arguments.push(DoubleValue(details.length.unwrap_or(0) as f64));
        let arguments = HandleValueArray::from(&arguments);
        rooted!(&in(realm) let this = global.reflector().get_jsobject().get());
        rooted!(&in(realm) let mut result = UndefinedValue());
        run_a_script::<crate::DomTypeHolder, _, _>(realm, global, |realm| {
            // SAFETY: everything is rooted, and of this realm.
            let is_done = unsafe {
                JS_CallFunctionValue(
                    realm,
                    this.handle(),
                    viewer.handle(),
                    &arguments,
                    result.handle_mut(),
                )
            };
            if !is_done {
                report_pending_exception(realm);
            }
        });
    }

    /// A promise, and a function for the worker that settles it in this thread.
    fn promise<T: Send + 'static>(
        &self,
        realm: &mut CurrentRealm,
        resolve: impl FnOnce(&mut JSContext, &PdfFile, T, &RootedPromise) + Send + 'static,
    ) -> (
        RootedPromise,
        impl FnOnce(Result<T, Problem>) + Send + 'static,
    ) {
        let promise = Promise::new_in_realm(realm);
        let trusted_promise = TrustedPromise::new(&promise);
        let this = Trusted::new(self);
        let tasks = self
            .global()
            .task_manager()
            .dom_manipulation_task_source()
            .to_sendable();
        let answer = move |answer: Result<T, Problem>| {
            tasks.queue(task!(pdf_answer: move |cx| {
                let promise = trusted_promise.root(cx);
                match answer {
                    Ok(answer) => resolve(cx, &this.root(), answer, &promise),
                    Err(problem) => promise.reject_native(cx, &DOMString::from(problem.name())),
                }
            }));
        };
        (promise, answer)
    }

    fn text_promise(
        &self,
        realm: &mut CurrentRealm,
    ) -> (
        RootedPromise,
        impl FnOnce(Result<String, Problem>) + Send + 'static,
    ) {
        self.promise(realm, |cx, _, text: String, promise| {
            promise.resolve_native(cx, &DOMString::from(text))
        })
    }
}

impl PdfFileMethods<crate::DomTypeHolder> for PdfFile {
    fn Received(&self) -> u64 {
        self.received.get()
    }

    fn Open(&self, realm: &mut CurrentRealm, password: DOMString) -> RootedPromise {
        let (promise, answer) = self.text_promise(realm);
        self.worker.open(password.to_string(), answer);
        promise
    }

    fn Read(&self, realm: &mut CurrentRealm, page: u32, turns: u32) -> RootedPromise {
        let (promise, answer) = self.text_promise(realm);
        self.worker.read(page as usize, turns, answer);
        promise
    }

    fn Draw(
        &self,
        realm: &mut CurrentRealm,
        page: u32,
        turns: u32,
        scale: script_bindings::num::Finite<f64>,
        left: u32,
        top: u32,
        width: u32,
        height: u32,
    ) -> RootedPromise {
        let (promise, answer) = self.promise(realm, |cx, this, picture: Picture, promise| {
            let picture = Snapshot::from_vec(
                Size2D::new(picture.width, picture.height),
                SnapshotPixelFormat::RGBA,
                SnapshotAlphaMode::Opaque,
                picture.pixels,
            );
            let picture = ImageBitmap::new(cx, &this.global(), picture);
            promise.resolve_native(cx, &picture);
        });
        let view = View {
            scale: *scale,
            turns,
            area: Some((left, top, width, height)),
        };
        self.worker.draw(page as usize, view, answer);
        promise
    }

    fn Print(
        &self,
        realm: &mut CurrentRealm,
        page: u32,
        turns: u32,
        scale: script_bindings::num::Finite<f64>,
    ) -> RootedPromise {
        let (promise, answer) = self.text_promise(realm);
        let view = View {
            scale: *scale,
            turns,
            area: None,
        };
        self.worker.print(page as usize, view, answer);
        promise
    }

    fn Fill(&self, realm: &mut CurrentRealm, values: DOMString) -> RootedPromise {
        let (promise, answer) = self.text_promise(realm);
        self.worker.fill(values.to_string(), answer);
        promise
    }

    fn File(&self, realm: &mut CurrentRealm) -> RootedPromise {
        let (promise, answer) = self.promise(realm, |cx, this, bytes: Arc<Vec<u8>>, promise| {
            let file = BlobImpl::new_from_bytes(bytes.to_vec(), "application/pdf".to_owned());
            let file = Blob::new(cx, &this.global(), file);
            promise.resolve_native(cx, &file);
        });
        self.worker.file(answer);
        promise
    }
}
