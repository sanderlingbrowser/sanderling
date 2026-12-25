//! The V8 notions the compiler and the executor share: the runtime functions and intrinsics code may call, the
//! native-context functions, and the kinds of functions, scopes and variables. Only what j8 uses is listed.

/// A runtime function (`callrt`); the `Inline…` ones run the intrinsic of the same name.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
#[repr(u16)]
pub enum Runtime {
    LoadLookupSlotForCall,
    ThrowStaticPrototypeError,
    ThrowUnsupportedSuperError,
    DefineClass,
    LoadFromSuper,
    LoadKeyedFromSuper,
    StoreKeyedToSuper,
    StoreToSuper,
    ResolvePossiblyDirectEval,
    ThrowIteratorResultNotAnObject,
    ThrowPatternAssignmentNonCoercible,
    ThrowSymbolAsyncIteratorInvalid,
    ThrowThrowMethodMissing,
    ThrowTypeError,
    DynamicImportCall,
    CreatePrivateAccessors,
    DefineAccessorPropertyUnchecked,
    InternalSetPrototype,
    LoadPrivateGetter,
    LoadPrivateSetter,
    ThrowConstAssignError,
    DeclareEvalFunction,
    DeclareEvalVar,
    DeclareGlobals,
    CreatePrivateNameSymbol,
    CreatePrivateBrandSymbol,
    InlineAsyncFunctionAwait,
    InlineAsyncFunctionEnter,
    InlineAsyncFunctionReject,
    InlineAsyncFunctionResolve,
    InlineAsyncGeneratorAwait,
    InlineAsyncGeneratorReject,
    InlineAsyncGeneratorResolve,
    InlineAsyncGeneratorYieldWithAwait,
    InlineCreateJSGeneratorObject,
    InlineGeneratorClose,
    InlineGeneratorGetResumeMode,
    InlineCreateAsyncFromSyncIterator,
    InlineGetImportMetaObject,
    InlineCopyDataProperties,
    InlineCopyDataPropertiesWithExcludedPropertiesOnStack,
    InlineGeneratorYieldResult,
    InitializeDisposableStack,
    AddDisposableValue,
    AddAsyncDisposableValue,
    SuppressInDisposableStack,
    DisposeDisposableStack,
    FinishDisposableStack,
    /// The parts of a template, primitives but for the last one, as one string.
    JoinTemplate,
    /// `Array.prototype` if nothing would show that an array goes to its parts without an iterator, else undefined.
    ArraysArePlain,
    /// Puts the first elements of an array into the other arguments' registers, and says whether nothing would show that no iterator did.
    TakeElements,
    /// The array, the index to go on at and a value: adds what that has and gives the next index, or undefined if that takes an iterator.
    AppendElements,
    /// An iterator and its `next` method: if it goes over the entries of a map or set and nothing would show that they are no arrays, puts the key and
    /// the value of the next one into the registers after the first, and gives whether there was none left. Else undefined, and nothing is done.
    StepEntry,
}

impl Runtime {
    /// The value numbered `v`.
    pub const fn from_u16(v: u16) -> Option<Self> {
        Some(match v {
            0 => Self::LoadLookupSlotForCall,
            1 => Self::ThrowStaticPrototypeError,
            2 => Self::ThrowUnsupportedSuperError,
            3 => Self::DefineClass,
            4 => Self::LoadFromSuper,
            5 => Self::LoadKeyedFromSuper,
            6 => Self::StoreKeyedToSuper,
            7 => Self::StoreToSuper,
            8 => Self::ResolvePossiblyDirectEval,
            9 => Self::ThrowIteratorResultNotAnObject,
            10 => Self::ThrowPatternAssignmentNonCoercible,
            11 => Self::ThrowSymbolAsyncIteratorInvalid,
            12 => Self::ThrowThrowMethodMissing,
            13 => Self::ThrowTypeError,
            14 => Self::DynamicImportCall,
            15 => Self::CreatePrivateAccessors,
            16 => Self::DefineAccessorPropertyUnchecked,
            17 => Self::InternalSetPrototype,
            18 => Self::LoadPrivateGetter,
            19 => Self::LoadPrivateSetter,
            20 => Self::ThrowConstAssignError,
            21 => Self::DeclareEvalFunction,
            22 => Self::DeclareEvalVar,
            23 => Self::DeclareGlobals,
            24 => Self::CreatePrivateNameSymbol,
            25 => Self::CreatePrivateBrandSymbol,
            26 => Self::InlineAsyncFunctionAwait,
            27 => Self::InlineAsyncFunctionEnter,
            28 => Self::InlineAsyncFunctionReject,
            29 => Self::InlineAsyncFunctionResolve,
            30 => Self::InlineAsyncGeneratorAwait,
            31 => Self::InlineAsyncGeneratorReject,
            32 => Self::InlineAsyncGeneratorResolve,
            33 => Self::InlineAsyncGeneratorYieldWithAwait,
            34 => Self::InlineCreateJSGeneratorObject,
            35 => Self::InlineGeneratorClose,
            36 => Self::InlineGeneratorGetResumeMode,
            37 => Self::InlineCreateAsyncFromSyncIterator,
            38 => Self::InlineGetImportMetaObject,
            39 => Self::InlineCopyDataProperties,
            40 => Self::InlineCopyDataPropertiesWithExcludedPropertiesOnStack,
            41 => Self::InlineGeneratorYieldResult,
            42 => Self::InitializeDisposableStack,
            43 => Self::AddDisposableValue,
            44 => Self::AddAsyncDisposableValue,
            45 => Self::SuppressInDisposableStack,
            46 => Self::DisposeDisposableStack,
            47 => Self::FinishDisposableStack,
            48 => Self::JoinTemplate,
            49 => Self::ArraysArePlain,
            50 => Self::TakeElements,
            51 => Self::AppendElements,
            52 => Self::StepEntry,
            _ => return None,
        })
    }
}

/// An intrinsic (`callin`).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
#[repr(u8)]
pub enum Intrinsic {
    AsyncFunctionAwait,
    AsyncFunctionEnter,
    AsyncFunctionReject,
    AsyncFunctionResolve,
    AsyncGeneratorAwait,
    AsyncGeneratorReject,
    AsyncGeneratorResolve,
    AsyncGeneratorYieldWithAwait,
    CreateJSGeneratorObject,
    GeneratorGetResumeMode,
    GeneratorClose,
    GetImportMetaObject,
    CopyDataProperties,
    CopyDataPropertiesWithExcludedPropertiesOnStack,
    GeneratorYieldResult,
    CreateAsyncFromSyncIterator,
}

impl Intrinsic {
    /// The value numbered `v`.
    pub const fn from_u8(v: u8) -> Option<Self> {
        Some(match v {
            0 => Self::AsyncFunctionAwait,
            1 => Self::AsyncFunctionEnter,
            2 => Self::AsyncFunctionReject,
            3 => Self::AsyncFunctionResolve,
            4 => Self::AsyncGeneratorAwait,
            5 => Self::AsyncGeneratorReject,
            6 => Self::AsyncGeneratorResolve,
            7 => Self::AsyncGeneratorYieldWithAwait,
            8 => Self::CreateJSGeneratorObject,
            9 => Self::GeneratorGetResumeMode,
            10 => Self::GeneratorClose,
            11 => Self::GetImportMetaObject,
            12 => Self::CopyDataProperties,
            13 => Self::CopyDataPropertiesWithExcludedPropertiesOnStack,
            14 => Self::GeneratorYieldResult,
            15 => Self::CreateAsyncFromSyncIterator,
            _ => return None,
        })
    }
}

/// A function of the native context (`calljsrt`).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
#[repr(u8)]
pub enum NativeContextIndex {
    ReflectApply,
    ReflectConstruct,
}

impl NativeContextIndex {
    /// The value numbered `v`.
    pub const fn from_u8(v: u8) -> Option<Self> {
        Some(match v {
            0 => Self::ReflectApply,
            1 => Self::ReflectConstruct,
            _ => return None,
        })
    }
}

/// V8's `FunctionKind`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
#[repr(u8)]
pub enum FunctionKind {
    NormalFunction,
    Module,
    ModuleWithTopLevelAwait,
    BaseConstructor,
    DefaultBaseConstructor,
    DefaultDerivedConstructor,
    DerivedConstructor,
    GetterFunction,
    StaticGetterFunction,
    SetterFunction,
    StaticSetterFunction,
    ArrowFunction,
    AsyncArrowFunction,
    AsyncFunction,
    AsyncConciseMethod,
    StaticAsyncConciseMethod,
    AsyncConciseGeneratorMethod,
    StaticAsyncConciseGeneratorMethod,
    AsyncGeneratorFunction,
    GeneratorFunction,
    ConciseGeneratorMethod,
    StaticConciseGeneratorMethod,
    ConciseMethod,
    StaticConciseMethod,
    ClassMembersInitializerFunction,
    ClassMembersInitializerFunctionPrecededByStatic,
    ClassStaticInitializerFunction,
    ClassStaticInitializerFunctionPrecededByMember,
    Invalid,
}

/// V8's `ScopeType`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
#[repr(u8)]
pub enum ScopeType {
    ScriptScope,
    ReplModeScope,
    EvalScope,
    ModuleScope,
    ClassScope,
    FunctionScope,
    CatchScope,
    BlockScope,
    WithScope,
    ShadowRealmScope,
}

/// V8's `VariableMode`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
#[repr(u8)]
pub enum VariableMode {
    Let,
    Const,
    Using,
    AwaitUsing,
    Var,
    Temporary,
    Dynamic,
    DynamicGlobal,
    DynamicLocal,
    PrivateMethod,
    PrivateSetterOnly,
    PrivateGetterOnly,
    PrivateGetterAndSetter,
}
