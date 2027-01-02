use j8builtins::Builtins;
use j8executor::Executor;
use j8framework::{CreateParams, Isolate, JsObject, ObjectBrand, Property, Scope, Value};
use j8platform::DefaultPlatform;

fn keys<'scope>(a: &mut Scope<'scope, '_>) -> (JsObject<'scope>, JsObject<'scope>) {
    let object = a.get_named(a.context.global.into(), "Object").unwrap().as_object().unwrap();
    let keys = a.get_named(object.into(), "keys").unwrap().as_object().unwrap();
    (object, keys)
}

#[test]
fn cached_key_count_follows_the_original_callable_lifetime() {
    let platform = DefaultPlatform::default();
    let executor = Executor::default();
    let mut isolate = Isolate::new(&platform, CreateParams::default());
    let realm = isolate.create_context(&Builtins);
    let other = isolate.create_context(&Builtins);
    let foreign = isolate.enter(&other, &executor, |a| {
        let (_, original) = keys(a);
        a.mc.stash::<ObjectBrand>(original)
    });
    let observed = isolate.enter(&realm, &executor, |a| {
        let (object, original) = keys(a);
        let row = a.object();
        row.define(a.mc, "one", Property::data(Value::Number(1.0)));
        a.own_enumerable_array(row).unwrap();
        assert_eq!(a.cached_object_keys_length(original.into(), row.into()), Some(1));
        assert_eq!(a.cached_object_keys_length(a.mc.fetch(&foreign).into(), row.into()), None);
        let observed = a.mc.weak::<ObjectBrand>(original);
        assert!(a.delete_property(object, "keys".into()).unwrap());
        // A saved original still works after replacement.
        assert_eq!(a.cached_object_keys_length(original.into(), row.into()), Some(1));
        observed
    });
    for _ in 0..3 {
        isolate.collect();
    }
    assert!(observed.is_cleared(), "the realm retained a deleted Object.keys");
    isolate.enter(&realm, &executor, |a| {
        let row = a.object();
        row.define(a.mc, "one", Property::data(Value::Number(1.0)));
        a.own_enumerable_array(row).unwrap();
        assert_eq!(a.cached_object_keys_length(a.mc.fetch(&foreign).into(), row.into()), None);
    });
}
