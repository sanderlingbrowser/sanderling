/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at http://mozilla.org/MPL/2.0/. */

use std::ptr;
use std::sync::Arc;

use mozjs::jsapi::JS::CompileModuleScriptToStencil2;
use mozjs::jsapi::OnNewGlobalHookOption;
use mozjs::jsval::UndefinedValue;
use mozjs::offthread::{compile_to_stencil_offthread, CompilationResult, FrontendContext};
use mozjs::realm::AutoRealm;
use mozjs::rooted;
use mozjs::rust::wrappers2::{
    ConvertFrontendErrorsToRuntimeErrors, InstantiateGlobalStencil, InstantiateModuleStencil,
    JS_ExecuteScript, JS_NewGlobalObject, ModuleEvaluate, ModuleLink,
};
use mozjs::rust::{
    error_info_from_exception_stack, evaluate_script, transform_str_to_source_text,
    CompileOptionsWrapper, JSEngine, RealmOptions, Runtime, Stencil, SIMPLE_GLOBAL_CLASS,
};

#[test]
#[cfg_attr(target_arch = "wasm32", ignore)]
fn offthread() {
    let engine = JSEngine::init().unwrap();
    let mut runtime = Runtime::new(engine.handle());
    let context = runtime.cx();
    let h_option = OnNewGlobalHookOption::FireOnNewGlobalHook;
    let c_option = RealmOptions::default();

    unsafe {
        rooted!(&in(context) let global = JS_NewGlobalObject(
            context,
            &SIMPLE_GLOBAL_CLASS,
            ptr::null_mut(),
            h_option,
            &*c_option,
        ));

        let mut realm = AutoRealm::new_from_handle(context, global.handle());
        let context = &mut realm;

        let src = Arc::new("1 + 1".to_string());
        let options = CompileOptionsWrapper::new(context, c"test".to_owned(), 1);
        let options_ptr = options.ptr as *const _;

        let offthread_token =
            compile_to_stencil_offthread(options_ptr, src, move |result| Some(result));
        let compilation_result = offthread_token.finish().expect("Offthread parsing failed");

        let CompilationResult {
            stencil,
            mut storage,
            fc,
            compile_options,
        } = compilation_result;

        let instantiate_options = (&compile_options).into();

        rooted!(&in(context) let script = InstantiateGlobalStencil(
            context,
            &instantiate_options,
            *stencil.unwrap(),
            storage.as_mut_ptr(),
        ));

        rooted!(&in(context) let mut rval = UndefinedValue());
        let result = JS_ExecuteScript(context, script.handle(), rval.handle_mut());
        assert!(result);
        assert_eq!(rval.get().to_int32(), 2);

        // A module, which each instance of the stencil runs anew.
        let options = CompileOptionsWrapper::new(context, c"module".to_owned(), 1);
        let fc = FrontendContext::new(None);
        let mut text = transform_str_to_source_text("globalThis.runs = (globalThis.runs ?? 0) + 1;");
        let stencil = Stencil::from_raw(CompileModuleScriptToStencil2(*fc, options.ptr, &mut text));
        assert!(!stencil.is_null());
        for runs in 1..3 {
            rooted!(&in(context) let module = InstantiateModuleStencil(
                context,
                &instantiate_options,
                *stencil,
                ptr::null_mut(),
            ));
            assert!(ModuleLink(context, module.handle()));
            assert!(ModuleEvaluate(context, module.handle(), rval.handle_mut()));
            let options = CompileOptionsWrapper::new(context, c"runs".to_owned(), 1);
            evaluate_script(context, global.handle(), "runs", rval.handle_mut(), options).unwrap();
            assert_eq!(rval.get().to_int32(), runs);
        }

        // An error waits in the frontend context, and says where it is.
        let mut text = transform_str_to_source_text("// ä😀\nlet a; /* ä😀 */ let = = 1;");
        let stencil = Stencil::from_raw(CompileModuleScriptToStencil2(*fc, options.ptr, &mut text));
        assert!(stencil.is_null());
        assert!(ConvertFrontendErrorsToRuntimeErrors(context, *fc, options.ptr));
        let error = error_info_from_exception_stack(context, rval.handle_mut()).unwrap();
        // The column counts UTF-16 units.
        assert_eq!((error.filename.as_str(), error.line, error.col), ("module", 2, 24));
    }
}
