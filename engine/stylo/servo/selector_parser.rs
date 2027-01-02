/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/. */

#![deny(missing_docs)]

//! Servo's selector parser.

use crate::FxHashMap;
use crate::attr::{AttrIdentifier, AttrValue};
use crate::computed_value_flags::ComputedValueFlags;
use crate::derives::*;
use crate::dom::{OpaqueNode, TElement, TNode};
use crate::invalidation::element::document_state::InvalidationMatchingData;
use crate::invalidation::element::element_wrapper::ElementSnapshot;
use crate::properties::longhands::display::computed_value::T as Display;
use crate::properties::{ComputedValues, PropertyFlags};
use crate::selector_parser::AttrValue as SelectorAttrValue;
use crate::selector_parser::{Direction, PseudoElementCascadeType, SelectorParser};
use crate::values::{AtomIdent, AtomString};
use crate::{Atom, CaseSensitivityExt, LocalName, Namespace, Prefix};
use cssparser::{Parser as CssParser, ToCss, match_ignore_ascii_case, serialize_identifier};
use dom::{DocumentState, ElementState};
use selectors::attr::{AttrSelectorOperation, CaseSensitivity, NamespaceConstraint};
use selectors::parser::SelectorParseErrorKind;
use std::fmt;
use std::mem;
use std::ops::{Deref, DerefMut};
use style_traits::{CssWriter, ParseError, StyleParseErrorKind};

/// A pseudo-element, both public and private.
///
/// NB: If you add to this list, be sure to update `each_simple_pseudo_element` too.
#[derive(
    Clone, Copy, Debug, Deserialize, Eq, Hash, MallocSizeOf, PartialEq, Serialize, ToShmem,
)]
#[allow(missing_docs)]
#[repr(u8)]
pub enum PseudoElement {
    // Eager pseudos. Keep these first so that eager_index() works.
    After = 0,
    Before,
    Selection,
    // Make sure the UA sheet has the !important rules some of the
    // APPLIES_TO_PLACEHOLDER properties expect!
    FirstLetter,
    FirstLine,
    // Sanderling: only elements in the top layer have one. It is eager so that it can have
    // transitions and animations.
    Backdrop,

    // Non-eager pseudos.
    DetailsContent,
    Marker,

    // Implemented pseudos. These pseudo elements are representing the
    // elements within an UA shadow DOM, and matching the elements with
    // their appropriate styles.
    ColorSwatch,
    /// Sanderling: the text of a subtitle, `::cue`.
    Cue,
    FileSelectorButton,
    Placeholder,
    SliderFill,
    SliderThumb,
    SliderTrack,
    MozProgressBar,

    // Sanderling: the pictures of a view transition, elements in a shadow tree of the root.
    ViewTransition,
    ViewTransitionGroup(TransitionPart),
    ViewTransitionImagePair(TransitionPart),
    ViewTransitionOld(TransitionPart),
    ViewTransitionNew(TransitionPart),

    // Sanderling: the parts of scroll bars. Layout asks for their styles when it paints one. Pages
    // name the last four together with the others, but nothing is drawn for them.
    WebkitScrollbar,
    WebkitScrollbarThumb,
    WebkitScrollbarTrack,
    WebkitScrollbarTrackPiece,
    WebkitScrollbarButton,
    WebkitScrollbarCorner,
    WebkitResizer,

    // Private, Servo-specific implemented pseudos. Only matchable in UA sheet.
    ServoTextControlInnerContainer,
    ServoTextControlInnerEditor,

    // Other Servo-specific pseudos.
    ServoAnonymousBox,
    ServoAnonymousTable,
    ServoAnonymousTableCell,
    ServoAnonymousTableRow,
    ServoTableGrid,
    ServoTableWrapper,
}

/// The count of all pseudo-elements.
pub const PSEUDO_COUNT: usize = PseudoElement::ServoTableWrapper.index() + 1;

/// Sanderling: the name and the classes that a pseudo-element of a view transition has, or that a
/// selector asks for (`::view-transition-group(name.class)`). Pseudo-elements are copied in many
/// places, so this is the number of an entry in a table that lives as long as the process. Pages
/// use few names, and each is kept once.
#[derive(
    Clone, Copy, Debug, Deserialize, Eq, Hash, MallocSizeOf, PartialEq, Serialize, ToShmem,
)]
pub struct TransitionPart(u32);

/// A name (the empty atom for `*`), then the classes.
type NameAndClasses = Box<[Atom]>;

#[derive(Default)]
struct TransitionParts {
    entries: Vec<std::sync::Arc<NameAndClasses>>,
    numbers: FxHashMap<std::sync::Arc<NameAndClasses>, u32>,
}

static TRANSITION_PARTS: std::sync::LazyLock<std::sync::RwLock<TransitionParts>> =
    std::sync::LazyLock::new(Default::default);

impl TransitionPart {
    /// The part with this name and these classes. Without a name it stands for all of them.
    pub fn new(name: Option<&Atom>, classes: &[Atom]) -> Self {
        let entry: NameAndClasses = std::iter::once(name.cloned().unwrap_or_else(|| atom!("")))
            .chain(classes.iter().cloned())
            .collect();
        if let Some(number) = TRANSITION_PARTS.read().unwrap().numbers.get(&entry) {
            return Self(*number);
        }
        let parts = &mut *TRANSITION_PARTS.write().unwrap();
        let entry = std::sync::Arc::new(entry);
        Self(*parts.numbers.entry(entry).or_insert_with_key(|entry| {
            parts.entries.push(entry.clone());
            parts.entries.len() as u32 - 1
        }))
    }

    fn entry(self) -> std::sync::Arc<NameAndClasses> {
        TRANSITION_PARTS.read().unwrap().entries[self.0 as usize].clone()
    }

    /// The name, unless this stands for all names.
    pub fn name(self) -> Option<Atom> {
        Some(self.entry()[0].clone()).filter(|name| *name != atom!(""))
    }

    /// Whether an element with this name and these classes is one that `selector` asks for.
    pub fn is_matched_by(self, selector: Self) -> bool {
        if self == selector {
            return true;
        }
        let (own, wanted) = (self.entry(), selector.entry());
        (wanted[0] == atom!("") || wanted[0] == own[0]) &&
            wanted[1..].iter().all(|class| own[1..].contains(class))
    }

    /// <https://drafts.csswg.org/css-view-transitions-2/#typedef-pt-name-and-class-selector>
    fn parse(input: &mut CssParser, is_selector: bool) -> Result<Self, ParseError> {
        use crate::values::CustomIdent;
        use cssparser::Token;
        input.skip_whitespace();
        let has_star = is_selector && input.try_parse(|input| input.expect_delim('*')).is_ok();
        let name = if has_star {
            None
        } else {
            input
                .try_parse(|input| CustomIdent::parse(input, &[]))
                .ok()
                .map(|name| name.0)
        };
        let mut classes = Vec::new();
        while is_selector {
            let class = input.try_parse(|input| {
                match input.next_including_whitespace()? {
                    Token::Delim('.') => (),
                    _ => return Err(ParseError::unexpected_token()),
                }
                if input.try_parse(|input| input.expect_whitespace()).is_ok() {
                    return Err(ParseError::unexpected_token());
                }
                CustomIdent::parse(input, &[])
            });
            match class {
                Ok(class) => classes.push(class.0),
                Err(_) => break,
            }
        }
        if name.is_none() && !has_star && classes.is_empty() {
            return Err(ParseError::custom(StyleParseErrorKind::UnspecifiedError));
        }
        Ok(Self::new(name.as_ref(), &classes))
    }

    fn write<W: fmt::Write>(self, function: &str, dest: &mut W) -> fmt::Result {
        let entry = self.entry();
        dest.write_str("::view-transition-")?;
        dest.write_str(function)?;
        dest.write_char('(')?;
        if entry[0] == atom!("") {
            dest.write_char('*')?;
        } else {
            serialize_identifier(&entry[0], dest)?;
        }
        for class in &entry[1..] {
            dest.write_char('.')?;
            serialize_identifier(class, dest)?;
        }
        dest.write_char(')')
    }
}

impl ToCss for PseudoElement {
    fn to_css<W>(&self, dest: &mut W) -> fmt::Result
    where
        W: fmt::Write,
    {
        use self::PseudoElement::*;
        dest.write_str(match *self {
            After => "::after",
            Before => "::before",
            Selection => "::selection",
            FirstLetter => "::first-letter",
            FirstLine => "::first-line",
            Backdrop => "::backdrop",
            DetailsContent => "::details-content",
            Marker => "::marker",
            ColorSwatch => "::color-swatch",
            Cue => "::cue",
            FileSelectorButton => "::file-selector-button",
            Placeholder => "::placeholder",
            SliderFill => "::slider-fill",
            SliderTrack => "::slider-track",
            SliderThumb => "::slider-thumb",
            MozProgressBar => "::-moz-progress-bar",
            ViewTransition => "::view-transition",
            ViewTransitionGroup(part) => return part.write("group", dest),
            ViewTransitionImagePair(part) => return part.write("image-pair", dest),
            ViewTransitionOld(part) => return part.write("old", dest),
            ViewTransitionNew(part) => return part.write("new", dest),
            WebkitScrollbar => "::-webkit-scrollbar",
            WebkitScrollbarThumb => "::-webkit-scrollbar-thumb",
            WebkitScrollbarTrack => "::-webkit-scrollbar-track",
            WebkitScrollbarTrackPiece => "::-webkit-scrollbar-track-piece",
            WebkitScrollbarButton => "::-webkit-scrollbar-button",
            WebkitScrollbarCorner => "::-webkit-scrollbar-corner",
            WebkitResizer => "::-webkit-resizer",
            ServoTextControlInnerContainer => "::-servo-text-control-inner-container",
            ServoTextControlInnerEditor => "::-servo-text-control-inner-editor",
            ServoAnonymousBox => "::-servo-anonymous-box",
            ServoAnonymousTable => "::-servo-anonymous-table",
            ServoAnonymousTableCell => "::-servo-anonymous-table-cell",
            ServoAnonymousTableRow => "::-servo-anonymous-table-row",
            ServoTableGrid => "::-servo-table-grid",
            ServoTableWrapper => "::-servo-table-wrapper",
        })
    }
}

impl ::selectors::parser::PseudoElement for PseudoElement {
    fn parses_as_element_backed(&self) -> bool {
        matches!(self, Self::DetailsContent)
    }

    fn accepts_state_pseudo_classes(&self) -> bool {
        self.is_scroll_bar_part() || self.has_argument()
    }

    fn is_in_pseudo_element_tree(&self) -> bool {
        self.has_argument()
    }

    fn specificity_count(&self) -> u32 {
        match self {
            Self::ViewTransitionGroup(part) |
            Self::ViewTransitionImagePair(part) |
            Self::ViewTransitionOld(part) |
            Self::ViewTransitionNew(part) => (*part != TransitionPart::new(None, &[])) as u32,
            _ => 1,
        }
    }
}

/// The number of eager pseudo-elements. Keep this in sync with cascade_type.
pub const EAGER_PSEUDO_COUNT: usize = 6;

impl PseudoElement {
    /// Gets the canonical index of this eagerly-cascaded pseudo-element.
    #[inline]
    pub fn eager_index(&self) -> usize {
        debug_assert!(self.is_eager());
        self.index()
    }

    /// An index for this pseudo-element to be indexed in an enumerated array.
    #[inline]
    pub const fn index(&self) -> usize {
        // SAFETY: An enum that is `repr(u8)` starts with its number, also if it holds more.
        unsafe { *(self as *const Self as *const u8) as usize }
    }

    /// Sanderling: whether this is a part of a view transition.
    #[inline]
    pub fn is_transition_part(&self) -> bool {
        matches!(
            self,
            Self::ViewTransition |
                Self::ViewTransitionGroup(..) |
                Self::ViewTransitionImagePair(..) |
                Self::ViewTransitionOld(..) |
                Self::ViewTransitionNew(..)
        )
    }

    /// Sanderling: whether the browser itself adds to the styles of this one.
    #[inline]
    pub fn is_named_view_transition(&self) -> bool {
        matches!(self, Self::ViewTransitionGroup(..))
    }

    /// Sanderling: whether an element that stands for this pseudo-element is one that a selector
    /// with `selector` is about.
    #[inline]
    pub fn is_matched_by(&self, selector: &Self) -> bool {
        match (self, selector) {
            (Self::ViewTransitionGroup(own), Self::ViewTransitionGroup(wanted)) |
            (Self::ViewTransitionImagePair(own), Self::ViewTransitionImagePair(wanted)) |
            (Self::ViewTransitionOld(own), Self::ViewTransitionOld(wanted)) |
            (Self::ViewTransitionNew(own), Self::ViewTransitionNew(wanted)) => {
                own.is_matched_by(*wanted)
            },
            _ => self == selector,
        }
    }

    /// Sanderling: as scripts see it. Only selectors tell about classes.
    pub fn without_classes(&self) -> Self {
        let plain = |part: &TransitionPart| TransitionPart::new(part.name().as_ref(), &[]);
        match self {
            Self::ViewTransitionGroup(part) => Self::ViewTransitionGroup(plain(part)),
            Self::ViewTransitionImagePair(part) => Self::ViewTransitionImagePair(plain(part)),
            Self::ViewTransitionOld(part) => Self::ViewTransitionOld(plain(part)),
            Self::ViewTransitionNew(part) => Self::ViewTransitionNew(plain(part)),
            _ => *self,
        }
    }

    /// Sanderling: the pseudo-element that a script names with this text, without the colons.
    pub fn parse_transition_part(text: &str) -> Option<Self> {
        if !crate::pref!("layout.css.view-transitions.enabled") {
            return None;
        }
        if text.eq_ignore_ascii_case("view-transition") {
            return Some(Self::ViewTransition);
        }
        let mut input = CssParser::new(text);
        let name = input.expect_function().ok()?.as_ref().to_owned();
        let part = input
            .parse_nested_block(|input| TransitionPart::parse(input, false))
            .ok()?;
        input.expect_exhausted().ok()?;
        Self::transition_part(&name, part)
    }

    fn transition_part(name: &str, part: TransitionPart) -> Option<Self> {
        Some(match_ignore_ascii_case! { name,
            "view-transition-group" => Self::ViewTransitionGroup(part),
            "view-transition-image-pair" => Self::ViewTransitionImagePair(part),
            "view-transition-old" => Self::ViewTransitionOld(part),
            "view-transition-new" => Self::ViewTransitionNew(part),
            _ => return None,
        })
    }

    /// An array of `None`, one per pseudo-element.
    pub fn pseudo_none_array<T>() -> [Option<T>; PSEUDO_COUNT] {
        std::array::from_fn(|_| None)
    }

    /// Creates a pseudo-element from an eager index.
    #[inline]
    pub fn from_eager_index(i: usize) -> Self {
        const _: () = assert!(EAGER_PSEUDO_COUNT <= (u8::MAX as usize));
        assert!(i < EAGER_PSEUDO_COUNT);
        let result = [
            PseudoElement::After,
            PseudoElement::Before,
            PseudoElement::Selection,
            PseudoElement::FirstLetter,
            PseudoElement::FirstLine,
            PseudoElement::Backdrop,
        ][i];
        debug_assert_eq!(result.index(), i);
        debug_assert!(result.is_eager());
        result
    }

    /// Whether the current pseudo element is ::before or ::after.
    #[inline]
    pub fn is_before_or_after(&self) -> bool {
        self.is_before() || self.is_after()
    }

    /// Whether this is an unknown ::-webkit- pseudo-element.
    #[inline]
    pub fn is_unknown_webkit_pseudo_element(&self) -> bool {
        false
    }

    /// Whether this pseudo-element is the ::marker pseudo.
    #[inline]
    pub fn is_marker(&self) -> bool {
        *self == PseudoElement::Marker
    }

    /// Whether this pseudo-element is the ::selection pseudo.
    #[inline]
    pub fn is_selection(&self) -> bool {
        *self == PseudoElement::Selection
    }

    /// Whether this pseudo-element is the ::before pseudo.
    #[inline]
    pub fn is_before(&self) -> bool {
        *self == PseudoElement::Before
    }

    /// Whether this pseudo-element is the ::after pseudo.
    #[inline]
    pub fn is_after(&self) -> bool {
        *self == PseudoElement::After
    }

    /// Whether the current pseudo element is :first-letter
    #[inline]
    pub fn is_first_letter(&self) -> bool {
        *self == PseudoElement::FirstLetter
    }

    /// Whether the current pseudo element is :first-line
    #[inline]
    pub fn is_first_line(&self) -> bool {
        *self == PseudoElement::FirstLine
    }

    /// Whether this pseudo-element is representing the color swatch
    /// inside an `<input>` element.
    #[inline]
    pub fn is_color_swatch(&self) -> bool {
        *self == PseudoElement::ColorSwatch
    }

    /// Sanderling: whether this is a part of a scroll bar.
    #[inline]
    pub fn is_scroll_bar_part(&self) -> bool {
        matches!(
            self,
            Self::WebkitScrollbar
                | Self::WebkitScrollbarThumb
                | Self::WebkitScrollbarTrack
                | Self::WebkitScrollbarTrackPiece
                | Self::WebkitScrollbarButton
                | Self::WebkitScrollbarCorner
                | Self::WebkitResizer
        )
    }

    /// Whether this pseudo-element is eagerly-cascaded.
    #[inline]
    pub fn is_eager(&self) -> bool {
        self.cascade_type() == PseudoElementCascadeType::Eager
    }

    /// Whether this pseudo-element is lazily-cascaded.
    #[inline]
    pub fn is_lazy(&self) -> bool {
        self.cascade_type() == PseudoElementCascadeType::Lazy
    }

    /// Whether this pseudo-element is for an anonymous box.
    pub fn is_anon_box(&self) -> bool {
        self.is_precomputed()
    }

    /// Whether this pseudo-element skips flex/grid container display-based
    /// fixup.
    #[inline]
    pub fn skip_item_display_fixup(&self) -> bool {
        !self.is_before_or_after()
    }

    /// Whether this pseudo-element is precomputed.
    #[inline]
    pub fn is_precomputed(&self) -> bool {
        self.cascade_type() == PseudoElementCascadeType::Precomputed
    }

    /// Returns which kind of cascade type has this pseudo.
    ///
    /// See the documentation for `PseudoElementCascadeType` for how we choose
    /// which cascade type to use.
    ///
    /// Note: Keep eager pseudos in sync with `EAGER_PSEUDO_COUNT` and
    /// `EMPTY_PSEUDO_ARRAY` in `style/data.rs`
    #[inline]
    pub fn cascade_type(&self) -> PseudoElementCascadeType {
        match *self {
            PseudoElement::After
            | PseudoElement::Before
            | PseudoElement::FirstLetter
            | PseudoElement::FirstLine
            | PseudoElement::Selection
            | PseudoElement::Backdrop => PseudoElementCascadeType::Eager,
            PseudoElement::ColorSwatch
            | PseudoElement::Cue
            | PseudoElement::FileSelectorButton
            | PseudoElement::Marker
            | PseudoElement::Placeholder
            | PseudoElement::DetailsContent
            | PseudoElement::SliderFill
            | PseudoElement::SliderThumb
            | PseudoElement::SliderTrack
            | PseudoElement::MozProgressBar
            | PseudoElement::ViewTransition
            | PseudoElement::ViewTransitionGroup(..)
            | PseudoElement::ViewTransitionImagePair(..)
            | PseudoElement::ViewTransitionOld(..)
            | PseudoElement::ViewTransitionNew(..)
            | PseudoElement::WebkitScrollbar
            | PseudoElement::WebkitScrollbarThumb
            | PseudoElement::WebkitScrollbarTrack
            | PseudoElement::WebkitScrollbarTrackPiece
            | PseudoElement::WebkitScrollbarButton
            | PseudoElement::WebkitScrollbarCorner
            | PseudoElement::WebkitResizer
            | PseudoElement::ServoTextControlInnerContainer
            | PseudoElement::ServoTextControlInnerEditor => PseudoElementCascadeType::Lazy,
            PseudoElement::ServoAnonymousBox
            | PseudoElement::ServoAnonymousTable
            | PseudoElement::ServoAnonymousTableCell
            | PseudoElement::ServoAnonymousTableRow
            | PseudoElement::ServoTableGrid
            | PseudoElement::ServoTableWrapper => PseudoElementCascadeType::Precomputed,
        }
    }

    /// Covert non-canonical pseudo-element to canonical one, and keep a
    /// canonical one as it is.
    pub fn canonical(&self) -> PseudoElement {
        self.clone()
    }

    /// Stub, only Gecko needs this
    pub fn pseudo_info(&self) {
        ()
    }

    /// Property flag that properties must have to apply to this pseudo-element.
    #[inline]
    pub fn property_restriction(&self) -> PropertyFlags {
        match self {
            PseudoElement::FirstLetter => PropertyFlags::APPLIES_TO_FIRST_LETTER,
            PseudoElement::FirstLine => PropertyFlags::APPLIES_TO_FIRST_LINE,
            PseudoElement::Marker if crate::pref!("layout.css.marker.restricted") => {
                PropertyFlags::APPLIES_TO_MARKER
            },
            PseudoElement::Placeholder => PropertyFlags::APPLIES_TO_PLACEHOLDER,
            // Sanderling: about the same properties, and no page can move subtitles with them.
            PseudoElement::Cue => PropertyFlags::APPLIES_TO_PLACEHOLDER,
            PseudoElement::Selection => PropertyFlags::APPLIES_TO_HIGHLIGHT,
            _ => PropertyFlags::empty(),
        }
    }

    /// Whether this pseudo-element should actually exist if it has
    /// the given styles.
    pub fn should_exist(&self, style: &ComputedValues) -> bool {
        let display = *style.get_box().get_display();
        if display == Display::None {
            return false;
        }
        if self.is_before_or_after() && style.ineffective_content_property() {
            return false;
        }

        true
    }

    /// Whether this pseudo-element is the ::highlight pseudo.
    pub fn is_highlight(&self) -> bool {
        false
    }

    /// Whether this pseudo-element takes an argument.
    #[inline]
    pub fn has_argument(&self) -> bool {
        self.is_transition_part() && !matches!(self, Self::ViewTransition)
    }

    /// Whether this pseudo-element is the ::target-text pseudo.
    #[inline]
    pub fn is_target_text(&self) -> bool {
        false
    }

    /// Whether this is a highlight pseudo-element that is styled lazily during
    /// painting rather than during the restyle traversal. These pseudos need
    /// explicit repaint triggering when their styles change.
    #[inline]
    pub fn is_lazy_painted_highlight_pseudo(&self) -> bool {
        self.is_selection() || self.is_highlight() || self.is_target_text()
    }

    /// Whether this pseudo-element is "element-backed", which means that it inherits from its regular
    /// flat tree parent, which might not be the originating element.
    #[inline]
    pub fn is_element_backed(&self) -> bool {
        use selectors::parser::PseudoElement;
        self.parses_as_element_backed()
            || self.is_transition_part()
            || matches!(
                self,
                Self::Placeholder
                    | Self::ColorSwatch
                    | Self::Cue
                    | Self::FileSelectorButton
                    | Self::SliderFill
                    | Self::SliderThumb
                    | Self::SliderTrack
                    | Self::MozProgressBar
                    | Self::ServoTextControlInnerContainer
                    | Self::ServoTextControlInnerEditor,
            )
    }
}

/// The type used for storing `:lang` arguments.
pub type Lang = Box<str>;

/// The type used to store the state argument to the `:state` pseudo-class.
#[derive(Clone, Debug, Eq, Hash, MallocSizeOf, PartialEq, ToCss, ToShmem)]
pub struct CustomState(pub AtomIdent);

/// A non tree-structural pseudo-class.
/// See https://drafts.csswg.org/selectors-4/#structural-pseudos
#[derive(Clone, Debug, Eq, Hash, MallocSizeOf, PartialEq, ToShmem)]
#[allow(missing_docs)]
pub enum NonTSPseudoClass {
    Active,
    /// Sanderling: `:active-view-transition`.
    ActiveViewTransition,
    /// Sanderling: `:active-view-transition-type(a, b)`.
    ActiveViewTransitionType(Box<[Atom]>),
    AnyLink,
    Autofill,
    Checked,
    /// The :state` pseudo-class.
    CustomState(CustomState),
    Default,
    Defined,
    /// Sanderling: `:dir()`, which Servo does not have.
    Dir(Direction),
    Disabled,
    Enabled,
    Focus,
    FocusWithin,
    FocusVisible,
    Fullscreen,
    /// Sanderling: `:heading` and `:heading(1, 2)`. `headingoffset` is not looked at.
    Heading(Option<Box<[i32]>>),
    /// Sanderling: only for the parts of scroll bars.
    Horizontal,
    Hover,
    InRange,
    Indeterminate,
    Invalid,
    Lang(Lang),
    Link,
    Modal,
    MozInert,
    MozMeterOptimum,
    MozMeterSubOptimum,
    MozMeterSubSubOptimum,
    MozTopmostModal,
    Open,
    Optional,
    OutOfRange,
    PlaceholderShown,
    PopoverOpen,
    ReadOnly,
    ReadWrite,
    Required,
    ServoNonZeroBorder,
    Target,
    UserInvalid,
    UserValid,
    Valid,
    /// Sanderling: only for the parts of scroll bars.
    Vertical,
    Visited,
}

impl ::selectors::parser::NonTSPseudoClass for NonTSPseudoClass {
    #[inline]
    fn is_active_or_hover(&self) -> bool {
        matches!(*self, NonTSPseudoClass::Active | NonTSPseudoClass::Hover)
    }

    #[inline]
    fn is_user_action_state(&self) -> bool {
        matches!(
            *self,
            NonTSPseudoClass::Active
                | NonTSPseudoClass::Hover
                | NonTSPseudoClass::Focus
                | NonTSPseudoClass::Horizontal
                | NonTSPseudoClass::Vertical
        )
    }

    fn visit<V>(&self, _: &mut V) -> bool {
        true
    }
}

impl ToCss for NonTSPseudoClass {
    fn to_css<W>(&self, dest: &mut W) -> fmt::Result
    where
        W: fmt::Write,
    {
        use self::NonTSPseudoClass::*;
        if let Lang(ref lang) = *self {
            dest.write_str(":lang(")?;
            serialize_identifier(lang, dest)?;
            return dest.write_char(')');
        }

        dest.write_str(match *self {
            Self::Active => ":active",
            Self::ActiveViewTransition => ":active-view-transition",
            Self::ActiveViewTransitionType(ref types) => {
                dest.write_str(":active-view-transition-type(")?;
                for (index, name) in types.iter().enumerate() {
                    if index > 0 {
                        dest.write_str(", ")?;
                    }
                    serialize_identifier(name, dest)?;
                }
                return dest.write_char(')');
            },
            Self::AnyLink => ":any-link",
            Self::Autofill => ":autofill",
            Self::Checked => ":checked",
            Self::CustomState(ref state) => {
                dest.write_str(":state(")?;
                state.0.to_css(dest)?;
                return dest.write_char(')');
            },
            Self::Default => ":default",
            Self::Defined => ":defined",
            Self::Dir(ref direction) => {
                dest.write_str(":dir(")?;
                style_traits::ToCss::to_css(direction, &mut CssWriter::new(dest))?;
                return dest.write_char(')');
            },
            Self::Disabled => ":disabled",
            Self::Enabled => ":enabled",
            Self::Focus => ":focus",
            Self::FocusVisible => ":focus-visible",
            Self::FocusWithin => ":focus-within",
            Self::Fullscreen => ":fullscreen",
            Self::Heading(None) => ":heading",
            Self::Heading(Some(ref levels)) => {
                dest.write_str(":heading(")?;
                for (index, level) in levels.iter().enumerate() {
                    if index > 0 {
                        dest.write_str(", ")?;
                    }
                    write!(dest, "{level}")?;
                }
                return dest.write_char(')');
            },
            Self::Horizontal => ":horizontal",
            Self::Hover => ":hover",
            Self::InRange => ":in-range",
            Self::Indeterminate => ":indeterminate",
            Self::Invalid => ":invalid",
            Self::Link => ":link",
            Self::Modal => ":modal",
            Self::MozInert => ":-moz-inert",
            Self::MozMeterOptimum => ":-moz-meter-optimum",
            Self::MozMeterSubOptimum => ":-moz-meter-sub-optimum",
            Self::MozMeterSubSubOptimum => ":-moz-meter-sub-sub-optimum",
            Self::MozTopmostModal => ":-moz-topmost-modal",
            Self::Open => ":open",
            Self::Optional => ":optional",
            Self::OutOfRange => ":out-of-range",
            Self::PlaceholderShown => ":placeholder-shown",
            Self::PopoverOpen => ":popover-open",
            Self::ReadOnly => ":read-only",
            Self::ReadWrite => ":read-write",
            Self::Required => ":required",
            Self::ServoNonZeroBorder => ":-servo-nonzero-border",
            Self::Target => ":target",
            Self::UserInvalid => ":user-invalid",
            Self::UserValid => ":user-valid",
            Self::Valid => ":valid",
            Self::Vertical => ":vertical",
            Self::Visited => ":visited",
            Self::Lang(_) => unreachable!(),
        })
    }
}

impl NonTSPseudoClass {
    /// Gets a given state flag for this pseudo-class. This is used to do
    /// selector matching, and it's set from the DOM.
    pub fn state_flag(&self) -> ElementState {
        match *self {
            Self::Active => ElementState::ACTIVE,
            Self::ActiveViewTransition | Self::ActiveViewTransitionType(_) => {
                ElementState::ACTIVE_VIEW_TRANSITION
            },
            Self::AnyLink => ElementState::VISITED_OR_UNVISITED,
            Self::Autofill => ElementState::AUTOFILL,
            Self::Checked => ElementState::CHECKED,
            Self::Default => ElementState::DEFAULT,
            Self::Defined => ElementState::DEFINED,
            Self::Dir(ref direction) => direction.element_state(),
            Self::Disabled => ElementState::DISABLED,
            Self::Enabled => ElementState::ENABLED,
            Self::Focus => ElementState::FOCUS,
            Self::FocusVisible => ElementState::FOCUSRING,
            Self::FocusWithin => ElementState::FOCUS_WITHIN,
            Self::Fullscreen => ElementState::FULLSCREEN,
            Self::Hover => ElementState::HOVER,
            Self::InRange => ElementState::INRANGE,
            Self::Indeterminate => ElementState::INDETERMINATE,
            Self::Invalid => ElementState::INVALID,
            Self::Link => ElementState::UNVISITED,
            Self::Modal => ElementState::MODAL,
            Self::MozInert => ElementState::INERT,
            Self::MozMeterOptimum => ElementState::OPTIMUM,
            Self::MozMeterSubOptimum => ElementState::SUB_OPTIMUM,
            Self::MozMeterSubSubOptimum => ElementState::SUB_SUB_OPTIMUM,
            Self::MozTopmostModal => ElementState::TOPMOST_MODAL,
            Self::Open => ElementState::OPEN,
            Self::Optional => ElementState::OPTIONAL_,
            Self::OutOfRange => ElementState::OUTOFRANGE,
            Self::PlaceholderShown => ElementState::PLACEHOLDER_SHOWN,
            Self::PopoverOpen => ElementState::POPOVER_OPEN,
            Self::ReadOnly => ElementState::READONLY,
            Self::ReadWrite => ElementState::READWRITE,
            Self::Required => ElementState::REQUIRED,
            Self::Target => ElementState::URLTARGET,
            Self::UserInvalid => ElementState::USER_INVALID,
            Self::UserValid => ElementState::USER_VALID,
            Self::Valid => ElementState::VALID,
            Self::Visited => ElementState::VISITED,
            Self::CustomState(_)
            | Self::Heading(_)
            | Self::Horizontal
            | Self::Lang(_)
            | Self::ServoNonZeroBorder
            | Self::Vertical => ElementState::empty(),
        }
    }

    /// Get the document state flag associated with a pseudo-class, if any.
    pub fn document_state_flag(&self) -> DocumentState {
        DocumentState::empty()
    }

    /// Returns true if the given pseudoclass should trigger style sharing cache revalidation.
    pub fn needs_cache_revalidation(&self) -> bool {
        // Sanderling: only an element with a direction of its own has it in its state.
        matches!(self, Self::Dir(_) | Self::ActiveViewTransitionType(_))
            || self.state_flag().is_empty() && !matches!(
                self,
                // Elements with the same style have the same name.
                Self::Heading(_) | Self::Horizontal | Self::Vertical
            )
    }
}

/// The abstract struct we implement the selector parser implementation on top
/// of.
#[derive(Clone, Debug, MallocSizeOf, PartialEq)]
pub struct SelectorImpl;

/// A set of extra data to carry along with the matching context, either for
/// selector-matching or invalidation.
#[derive(Debug, Default)]
pub struct ExtraMatchingData<'a> {
    /// The invalidation data to invalidate doc-state pseudo-classes correctly.
    pub invalidation_data: InvalidationMatchingData,

    /// The invalidation bits from matching container queries. These are here
    /// just for convenience mostly.
    pub cascade_input_flags: ComputedValueFlags,

    /// The style of the originating element in order to evaluate @container
    /// size queries affecting pseudo-elements.
    pub originating_element_style: Option<&'a ComputedValues>,
}

impl ::selectors::SelectorImpl for SelectorImpl {
    type PseudoElement = PseudoElement;
    type NonTSPseudoClass = NonTSPseudoClass;

    type ExtraMatchingData<'a> = ExtraMatchingData<'a>;
    type AttrValue = AtomString;
    type Identifier = AtomIdent;
    type LocalName = LocalName;
    type NamespacePrefix = Prefix;
    type NamespaceUrl = Namespace;
    type BorrowedLocalName = web_atoms::LocalName;
    type BorrowedNamespaceUrl = web_atoms::Namespace;
}

impl<'a, 'i> ::selectors::Parser<'i> for SelectorParser<'a> {
    type Impl = SelectorImpl;
    type Error = StyleParseErrorKind;

    #[inline]
    fn parse_nth_child_of(&self) -> bool {
        crate::pref!("layout.css.nth-child-of.enabled")
    }

    #[inline]
    fn parse_is_and_where(&self) -> bool {
        true
    }

    #[inline]
    fn parse_has(&self) -> bool {
        crate::pref!("layout.css.has-selector.enabled")
    }

    #[inline]
    fn parse_parent_selector(&self) -> bool {
        true
    }

    #[inline]
    fn parse_part(&self) -> bool {
        true
    }

    #[inline]
    fn allow_forgiving_selectors(&self) -> bool {
        !self.for_supports_rule
    }

    fn parse_non_ts_pseudo_class(&self, name: &str) -> Result<NonTSPseudoClass, ParseError> {
        let pseudo_class = match_ignore_ascii_case! { &name,
            "active" => NonTSPseudoClass::Active,
            "active-view-transition" if crate::pref!("layout.css.view-transitions.enabled") =>
                NonTSPseudoClass::ActiveViewTransition,
            "any-link" => NonTSPseudoClass::AnyLink,
            // Sanderling: with the older name too, on which whole lists of selectors would fail otherwise.
            "autofill" | "-webkit-autofill" => NonTSPseudoClass::Autofill,
            "checked" => NonTSPseudoClass::Checked,
            "default" => NonTSPseudoClass::Default,
            "defined" => NonTSPseudoClass::Defined,
            "disabled" => NonTSPseudoClass::Disabled,
            "enabled" => NonTSPseudoClass::Enabled,
            "focus" => NonTSPseudoClass::Focus,
            "focus-visible" => NonTSPseudoClass::FocusVisible,
            "focus-within" => NonTSPseudoClass::FocusWithin,
            "fullscreen" => NonTSPseudoClass::Fullscreen,
            "heading" => NonTSPseudoClass::Heading(None),
            "horizontal" => NonTSPseudoClass::Horizontal,
            "hover" => NonTSPseudoClass::Hover,
            "in-range" => NonTSPseudoClass::InRange,
            "indeterminate" => NonTSPseudoClass::Indeterminate,
            "invalid" => NonTSPseudoClass::Invalid,
            "link" => NonTSPseudoClass::Link,
            "modal" => NonTSPseudoClass::Modal,
            "open" => NonTSPseudoClass::Open,
            "optional" => NonTSPseudoClass::Optional,
            "out-of-range" => NonTSPseudoClass::OutOfRange,
            "placeholder-shown" => NonTSPseudoClass::PlaceholderShown,
            "popover-open" => NonTSPseudoClass::PopoverOpen,
            "read-only" => NonTSPseudoClass::ReadOnly,
            "read-write" => NonTSPseudoClass::ReadWrite,
            "required" => NonTSPseudoClass::Required,
            "target" => NonTSPseudoClass::Target,
            "user-invalid" => NonTSPseudoClass::UserInvalid,
            "user-valid" => NonTSPseudoClass::UserValid,
            "valid" => NonTSPseudoClass::Valid,
            "vertical" => NonTSPseudoClass::Vertical,
            "visited" => NonTSPseudoClass::Visited,
            "-moz-inert" => {
                if !self.in_user_agent_stylesheet() {
                    return Err(ParseError::custom(
                        SelectorParseErrorKind::UnexpectedIdent
                    ))
                }
                NonTSPseudoClass::MozInert
            },
            "-moz-meter-optimum" => NonTSPseudoClass::MozMeterOptimum,
            "-moz-meter-sub-optimum" => NonTSPseudoClass::MozMeterSubOptimum,
            "-moz-meter-sub-sub-optimum" => NonTSPseudoClass::MozMeterSubSubOptimum,
            "-moz-topmost-modal" => {
                if !self.in_user_agent_stylesheet() {
                    return Err(ParseError::custom(
                        SelectorParseErrorKind::UnexpectedIdent
                    ))
                }
                NonTSPseudoClass::MozTopmostModal
            },
            "-servo-nonzero-border" => {
                if !self.in_user_agent_stylesheet() {
                    return Err(ParseError::custom(
                        SelectorParseErrorKind::UnexpectedIdent
                    ))
                }
                NonTSPseudoClass::ServoNonZeroBorder
            },
            _ => return Err(ParseError::custom(SelectorParseErrorKind::UnexpectedIdent)),
        };

        Ok(pseudo_class)
    }

    fn parse_non_ts_functional_pseudo_class(
        &self,
        name: &str,
        parser: &mut CssParser<'i>,
        after_part: bool,
    ) -> Result<NonTSPseudoClass, ParseError> {
        let pseudo_class = match_ignore_ascii_case! { &name,
            "active-view-transition-type" if crate::pref!("layout.css.view-transitions.enabled") => {
                let types = parser.parse_comma_separated(|input| {
                    crate::values::CustomIdent::parse(input, &[]).map(|name| name.0)
                })?;
                NonTSPseudoClass::ActiveViewTransitionType(types.into())
            },
            "dir" => NonTSPseudoClass::Dir(Direction::parse(parser)?),
            "heading" => {
                let levels = parser.parse_comma_separated(|input| Ok(input.expect_integer()?))?;
                NonTSPseudoClass::Heading(Some(levels.into()))
            },
            "lang" if !after_part => {
                NonTSPseudoClass::Lang(parser.expect_ident_or_string()?.as_ref().into())
            },
            "state" => {
                let result = AtomIdent::from(parser.expect_ident()?.as_ref());
                NonTSPseudoClass::CustomState(CustomState(result))
            },
            _ => return Err(ParseError::custom(SelectorParseErrorKind::UnexpectedIdent)),
        };

        Ok(pseudo_class)
    }

    fn parse_pseudo_element(&self, name: &str) -> Result<PseudoElement, ParseError> {
        use self::PseudoElement::*;
        let pseudo_element = match_ignore_ascii_case! { &name,
            "before" => Before,
            "after" => After,
            "backdrop" => Backdrop,
            "selection" => Selection,
            "file-selector-button" => FileSelectorButton,
            "first-letter" => FirstLetter,
            "first-line" if crate::pref!("layout.css.first-line.enabled") => FirstLine,
            "marker" => Marker,
            "details-content" => DetailsContent,
            "color-swatch" => ColorSwatch,
            "cue" => Cue,
            "placeholder" => Placeholder,
            "-servo-text-control-inner-container" => {
                if !self.in_user_agent_stylesheet() {
                    return Err(ParseError::custom(SelectorParseErrorKind::UnexpectedIdent))
                }
                ServoTextControlInnerContainer
            },
            "-servo-text-control-inner-editor" => {
                if !self.in_user_agent_stylesheet() {
                    return Err(ParseError::custom(SelectorParseErrorKind::UnexpectedIdent))
                }
                ServoTextControlInnerEditor
            },
            "slider-fill" => SliderFill,
            "slider-thumb" => SliderThumb,
            "slider-track" => SliderTrack,
            // Sanderling: pages write these, as Chromium knows no others.
            "-webkit-slider-thumb" => SliderThumb,
            "-webkit-slider-runnable-track" => SliderTrack,
            "-moz-progress-bar" => MozProgressBar,
            "view-transition" if crate::pref!("layout.css.view-transitions.enabled") => {
                ViewTransition
            },
            "-webkit-scrollbar" => WebkitScrollbar,
            "-webkit-scrollbar-thumb" => WebkitScrollbarThumb,
            "-webkit-scrollbar-track" => WebkitScrollbarTrack,
            "-webkit-scrollbar-track-piece" => WebkitScrollbarTrackPiece,
            "-webkit-scrollbar-button" => WebkitScrollbarButton,
            "-webkit-scrollbar-corner" => WebkitScrollbarCorner,
            "-webkit-resizer" => WebkitResizer,
            "-servo-anonymous-box" => {
                if !self.in_user_agent_stylesheet() {
                    return Err(ParseError::custom(SelectorParseErrorKind::UnexpectedIdent))
                }
                ServoAnonymousBox
            },
            "-servo-anonymous-table" => {
                if !self.in_user_agent_stylesheet() {
                    return Err(ParseError::custom(SelectorParseErrorKind::UnexpectedIdent))
                }
                ServoAnonymousTable
            },
            "-servo-anonymous-table-row" => {
                if !self.in_user_agent_stylesheet() {
                    return Err(ParseError::custom(SelectorParseErrorKind::UnexpectedIdent))
                }
                ServoAnonymousTableRow
            },
            "-servo-anonymous-table-cell" => {
                if !self.in_user_agent_stylesheet() {
                    return Err(ParseError::custom(SelectorParseErrorKind::UnexpectedIdent))
                }
                ServoAnonymousTableCell
            },
            "-servo-table-grid" => {
                if !self.in_user_agent_stylesheet() {
                    return Err(ParseError::custom(SelectorParseErrorKind::UnexpectedIdent))
                }
                ServoTableGrid
            },
            "-servo-table-wrapper" => {
                if !self.in_user_agent_stylesheet() {
                    return Err(ParseError::custom(SelectorParseErrorKind::UnexpectedIdent))
                }
                ServoTableWrapper
            },
            _ => return Err(ParseError::custom(SelectorParseErrorKind::UnexpectedIdent))

        };

        Ok(pseudo_element)
    }

    fn parse_functional_pseudo_element(
        &self,
        name: &str,
        input: &mut CssParser<'i>,
    ) -> Result<PseudoElement, ParseError> {
        if crate::pref!("layout.css.view-transitions.enabled")
            && name.to_ascii_lowercase().starts_with("view-transition-")
            && let Ok(part) = input.try_parse(|input| TransitionPart::parse(input, true))
            && let Some(pseudo) = PseudoElement::transition_part(name, part)
        {
            return Ok(pseudo);
        }
        Err(ParseError::custom(SelectorParseErrorKind::UnexpectedIdent))
    }

    fn default_namespace(&self) -> Option<Namespace> {
        self.namespaces.default.as_ref().map(|ns| ns.clone())
    }

    fn namespace_for_prefix(&self, prefix: &Prefix) -> Option<Namespace> {
        self.namespaces.prefixes.get(prefix).cloned()
    }

    fn parse_host(&self) -> bool {
        true
    }

    fn parse_slotted(&self) -> bool {
        true
    }
}

impl SelectorImpl {
    /// A helper to traverse each eagerly cascaded pseudo-element, executing
    /// `fun` on it.
    #[inline]
    pub fn each_eagerly_cascaded_pseudo_element<F>(mut fun: F)
    where
        F: FnMut(PseudoElement),
    {
        for i in 0..EAGER_PSEUDO_COUNT {
            fun(PseudoElement::from_eager_index(i));
        }
    }
}

/// A map from elements to snapshots for the Servo style back-end.
#[derive(Debug)]
pub struct SnapshotMap(FxHashMap<OpaqueNode, ServoElementSnapshot>);

impl SnapshotMap {
    /// Create a new empty `SnapshotMap`.
    pub fn new() -> Self {
        SnapshotMap(FxHashMap::default())
    }

    /// Get a snapshot given an element.
    pub fn get<T: TElement>(&self, el: &T) -> Option<&ServoElementSnapshot> {
        self.0.get(&el.as_node().opaque())
    }
}

impl Deref for SnapshotMap {
    type Target = FxHashMap<OpaqueNode, ServoElementSnapshot>;

    fn deref(&self) -> &Self::Target {
        &self.0
    }
}

impl DerefMut for SnapshotMap {
    fn deref_mut(&mut self) -> &mut Self::Target {
        &mut self.0
    }
}

/// Servo's version of an element snapshot.
#[derive(Debug, Default, MallocSizeOf)]
pub struct ServoElementSnapshot {
    /// The stored state of the element.
    pub state: Option<ElementState>,
    /// The set of stored attributes and its values.
    pub attrs: Option<Vec<(AttrIdentifier, AttrValue)>>,
    /// The set of changed attributes and its values.
    pub changed_attrs: Vec<LocalName>,
    /// Whether the class attribute changed or not.
    pub class_changed: bool,
    /// Whether the id attribute changed or not.
    pub id_changed: bool,
    /// Whether other attributes other than id or class changed or not.
    pub other_attributes_changed: bool,
    /// Sanderling: the states that a script had given the element, if they changed.
    pub custom_states: Option<Vec<AtomIdent>>,
}

impl ServoElementSnapshot {
    /// Create an empty element snapshot.
    pub fn new() -> Self {
        Self::default()
    }

    /// Returns whether the id attribute changed or not.
    pub fn id_changed(&self) -> bool {
        self.id_changed
    }

    /// Returns whether the class attribute changed or not.
    pub fn class_changed(&self) -> bool {
        self.class_changed
    }

    /// Returns whether other attributes other than id or class changed or not.
    pub fn other_attr_changed(&self) -> bool {
        self.other_attributes_changed
    }

    fn get_attr(&self, namespace: &Namespace, name: &LocalName) -> Option<&AttrValue> {
        self.attrs
            .as_ref()?
            .iter()
            .find(|&&(ref ident, _)| ident.local_name == *name && ident.namespace == *namespace)
            .map(|&(_, ref v)| v)
    }

    /// Executes the callback once for each attribute that changed.
    #[inline]
    pub fn each_attr_changed<F>(&self, mut callback: F)
    where
        F: FnMut(&LocalName),
    {
        for name in &self.changed_attrs {
            callback(name)
        }
    }

    fn any_attr_ignore_ns<F>(&self, name: &LocalName, mut f: F) -> bool
    where
        F: FnMut(&AttrValue) -> bool,
    {
        self.attrs.as_ref().is_some_and(|attrs| {
            attrs
                .iter()
                .any(|&(ref ident, ref v)| ident.local_name == *name && f(v))
        })
    }
}

impl ElementSnapshot for ServoElementSnapshot {
    fn state(&self) -> Option<ElementState> {
        self.state.clone()
    }

    fn has_attrs(&self) -> bool {
        self.attrs.is_some()
    }

    fn id_attr(&self) -> Option<&Atom> {
        self.get_attr(&ns!(), &local_name!("id"))
            .map(|v| v.as_atom())
    }

    fn is_part(&self, part_name: &AtomIdent) -> bool {
        self.get_attr(&ns!(), &local_name!("part"))
            .is_some_and(|v| {
                v.as_tokens()
                    .iter()
                    .any(|atom| CaseSensitivity::CaseSensitive.eq_atom(atom, part_name))
            })
    }

    fn imported_part(&self, _: &AtomIdent) -> Option<AtomIdent> {
        None
    }

    fn has_class(&self, name: &AtomIdent, case_sensitivity: CaseSensitivity) -> bool {
        self.get_attr(&ns!(), &local_name!("class"))
            .map_or(false, |v| {
                v.as_tokens()
                    .iter()
                    .any(|atom| case_sensitivity.eq_atom(atom, name))
            })
    }

    fn each_class<F>(&self, mut callback: F)
    where
        F: FnMut(&AtomIdent),
    {
        if let Some(v) = self.get_attr(&ns!(), &local_name!("class")) {
            for class in v.as_tokens() {
                callback(AtomIdent::cast(class));
            }
        }
    }

    fn lang_attr(&self) -> Option<SelectorAttrValue> {
        self.get_attr(&ns!(xml), &local_name!("lang"))
            .or_else(|| self.get_attr(&ns!(), &local_name!("lang")))
            .map(|v| SelectorAttrValue::from(v as &str))
    }

    /// Returns true if the snapshot has stored state for custom states
    #[inline]
    fn has_custom_states(&self) -> bool {
        self.custom_states.is_some()
    }

    /// Returns true if the snapshot has a given CustomState
    #[inline]
    fn has_custom_state(&self, state: &AtomIdent) -> bool {
        self.custom_states
            .as_ref()
            .is_some_and(|states| states.contains(state))
    }

    #[inline]
    fn each_custom_state<F>(&self, callback: F)
    where
        F: FnMut(&AtomIdent),
    {
        self.custom_states.iter().flatten().for_each(callback)
    }
}

impl ServoElementSnapshot {
    /// selectors::Element::attr_matches
    pub fn attr_matches(
        &self,
        ns: &NamespaceConstraint<&Namespace>,
        local_name: &LocalName,
        operation: &AttrSelectorOperation<&AtomString>,
    ) -> bool {
        match *ns {
            NamespaceConstraint::Specific(ref ns) => self
                .get_attr(ns, local_name)
                .map_or(false, |value| value.eval_selector(operation)),
            NamespaceConstraint::Any => {
                self.any_attr_ignore_ns(local_name, |value| value.eval_selector(operation))
            },
        }
    }
}

/// Returns whether the language is matched, as defined by
/// [RFC 4647](https://tools.ietf.org/html/rfc4647#section-3.3.2).
pub fn extended_filtering(tag: &str, range: &str) -> bool {
    range.split(',').any(|lang_range| {
        // step 1
        let mut range_subtags = lang_range.split('\x2d');
        let mut tag_subtags = tag.split('\x2d');

        // step 2
        // Note: [Level-4 spec](https://drafts.csswg.org/selectors/#lang-pseudo) check for wild card
        if let (Some(range_subtag), Some(tag_subtag)) = (range_subtags.next(), tag_subtags.next()) {
            if !(range_subtag.eq_ignore_ascii_case(tag_subtag)
                || range_subtag.eq_ignore_ascii_case("*"))
            {
                return false;
            }
        }

        let mut current_tag_subtag = tag_subtags.next();

        // step 3
        for range_subtag in range_subtags {
            // step 3a
            if range_subtag == "*" {
                continue;
            }
            match current_tag_subtag.clone() {
                Some(tag_subtag) => {
                    // step 3c
                    if range_subtag.eq_ignore_ascii_case(tag_subtag) {
                        current_tag_subtag = tag_subtags.next();
                        continue;
                    }
                    // step 3d
                    if tag_subtag.len() == 1 {
                        return false;
                    }
                    // else step 3e - continue with loop
                    current_tag_subtag = tag_subtags.next();
                    if current_tag_subtag.is_none() {
                        return false;
                    }
                },
                // step 3b
                None => {
                    return false;
                },
            }
        }
        // step 4
        true
    })
}
