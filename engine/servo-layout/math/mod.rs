/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/. */

//! Sanderling: formulas.
//! <https://w3c.github.io/mathml-core/>

mod dictionary;
mod layout;
mod lengths;

use app_units::Au;
use layout_api::{LayoutElement, LayoutNode};
use malloc_size_of_derive::MallocSizeOf;
use script::layout_dom::ServoLayoutNode;
use servo_arc::Arc;
use style::dom::{NodeInfo, TElement};
use style::properties::ComputedValues;
use style::selector_parser::PseudoElement;
use web_atoms::{LocalName, local_name, ns};
use webrender_api::FontInstanceKey;

use self::dictionary::{OperatorDefaults, OperatorFlags, OperatorForm};
use self::lengths::MathLength;
use crate::PropagatedBoxTreeData;
use crate::cell::ArcRefCell;
use crate::construct_modern::{ModernContainerBuilder, ModernItemKind};
use crate::context::LayoutContext;
use crate::dom::{LayoutBox, NodeExt, WeakLayoutBox};
use crate::dom_traversal::{NodeAndStyleInfo, NonReplacedContents, PseudoElementContentItem};
use crate::flow::{BlockContainer, BlockFormattingContext, BlockLevelBox};
use crate::formatting_contexts::{
    IndependentFormattingContext, IndependentFormattingContextContents,
};
use crate::geom::PhysicalRect;
use crate::layout_box_base::LayoutBoxBase;
use crate::positioned::AbsolutelyPositionedBox;
use crate::style_ext::LayoutStyle;
use crate::taffy::{TaffyItemBox, TaffyItemBoxInner};

/// An element with `display: math` or `display: inline math`.
#[derive(Debug, MallocSizeOf)]
pub(crate) struct MathContainer {
    /// These are the same boxes as in a grid, since both only have independent boxes in them.
    children: Vec<ArcRefCell<TaffyItemBox>>,
    #[ignore_malloc_size_of = "Small"]
    kind: MathKind,
    style: Arc<ComputedValues>,
}

/// What is special about the layout of an element.
#[derive(Debug)]
enum MathKind {
    /// Everything in a row. This is also for elements with the wrong number of children.
    Row {
        /// Whether this is a `<math>`.
        is_root: bool,
    },
    /// What is in an `<mtd>`.
    Cell,
    Operator(Box<Operator>),
    /// `<mtext>`, which counts as space next to an operator.
    Text,
    Space(Box<SpaceAttributes>),
    Padded(Box<SpaceAttributes>),
    Fraction {
        line_thickness: Option<MathLength>,
    },
    SquareRoot,
    Root,
    Subscript,
    Superscript,
    SubscriptAndSuperscript,
    Multiscripts,
    /// Separates the scripts before from those after the base.
    Prescripts,
    Under {
        is_accent: bool,
    },
    Over {
        is_accent: bool,
    },
    UnderAndOver {
        is_accent_under: bool,
        is_accent: bool,
    },
}

#[derive(Debug, Default)]
struct SpaceAttributes {
    width: Option<MathLength>,
    height: Option<MathLength>,
    depth: Option<MathLength>,
    lspace: Option<MathLength>,
    voffset: Option<MathLength>,
}

/// The attributes of an `<mo>`, and what is in it.
#[derive(Debug)]
struct Operator {
    /// Empty if there is more than text in it.
    text: String,
    form: Option<OperatorForm>,
    /// The flags that are set, and those that are off, by attributes.
    flags_on: OperatorFlags,
    flags_off: OperatorFlags,
    lspace: Option<MathLength>,
    rspace: Option<MathLength>,
    min_size: Option<MathLength>,
    max_size: Option<MathLength>,
}

impl Operator {
    fn new(node: &ServoLayoutNode) -> Self {
        let mut text = String::new();
        for child in node.dom_children() {
            if child.is_text_node() {
                text.push_str(&child.text_content());
            } else if child.as_element().is_some() {
                text.clear();
                break;
            }
        }
        let text = text.split_ascii_whitespace().collect::<Vec<_>>().join(" ");

        // <https://w3c.github.io/mathml-core/#layout-of-mtext>
        let text = match &*text {
            "-" => MINUS.to_owned(),
            _ => text,
        };

        let attributes = Attributes(node);
        let mut flags_on = OperatorFlags::empty();
        let mut flags_off = OperatorFlags::empty();
        for (name, flag) in [
            (local_name!("stretchy"), OperatorFlags::STRETCHY),
            (LocalName::from("symmetric"), OperatorFlags::SYMMETRIC),
            (LocalName::from("largeop"), OperatorFlags::LARGE),
            (local_name!("movablelimits"), OperatorFlags::MOVABLE_LIMITS),
        ] {
            match attributes.boolean(&name) {
                Some(true) => flags_on |= flag,
                Some(false) => flags_off |= flag,
                None => {}
            }
        }
        let form = attributes.text(&LocalName::from("form")).and_then(|form| {
            [
                ("infix", OperatorForm::Infix),
                ("prefix", OperatorForm::Prefix),
                ("postfix", OperatorForm::Postfix),
            ]
            .into_iter()
            .find_map(|(name, value)| form.eq_ignore_ascii_case(name).then_some(value))
        });
        Self {
            text,
            form,
            flags_on,
            flags_off,
            lspace: attributes.length(&local_name!("lspace")),
            rspace: attributes.length(&local_name!("rspace")),
            min_size: attributes.length(&local_name!("minsize")),
            max_size: attributes.length(&LocalName::from("maxsize")),
        }
    }

    /// What the operator does in a form, if no attribute says another one.
    fn defaults(&self, form: OperatorForm) -> OperatorDefaults {
        let mut defaults = dictionary::look_up(&self.text, self.form.unwrap_or(form));
        defaults.flags = (defaults.flags | self.flags_on) - self.flags_off;
        defaults
    }

    /// The character, if there is only one. Others can't be stretched.
    fn character(&self) -> Option<char> {
        let mut characters = self.text.chars();
        characters.next().filter(|_| characters.as_str().is_empty())
    }
}

/// What a hyphen in an operator looks like.
const MINUS: &str = "\u{2212}";

struct Attributes<'a, 'dom>(&'a ServoLayoutNode<'dom>);

impl Attributes<'_, '_> {
    fn text(&self, name: &LocalName) -> Option<String> {
        let element = self.0.as_element()?;
        element
            .attribute_as_str(&ns!(), name)
            .map(|value| value.trim_ascii().to_owned())
    }

    fn boolean(&self, name: &LocalName) -> Option<bool> {
        let value = self.text(name)?;
        if value.eq_ignore_ascii_case("true") {
            return Some(true);
        }
        value.eq_ignore_ascii_case("false").then_some(false)
    }

    fn length(&self, name: &LocalName) -> Option<MathLength> {
        MathLength::parse(&self.text(name)?)
    }

    fn space(&self) -> Box<SpaceAttributes> {
        Box::new(SpaceAttributes {
            width: self.length(&local_name!("width")),
            height: self.length(&local_name!("height")),
            depth: self.length(&LocalName::from("depth")),
            lspace: None,
            voffset: None,
        })
    }
}

impl MathKind {
    fn new(info: &NodeAndStyleInfo) -> Self {
        let node = &info.node;
        let row = MathKind::Row { is_root: false };
        let Some(element) = node
            .as_element()
            .filter(|_| node.pseudo_element_chain().is_empty())
        else {
            return row;
        };
        let attributes = Attributes(node);
        let is_accent = |name| attributes.boolean(&name) == Some(true);
        match &**element.local_name() {
            "math" => MathKind::Row { is_root: true },
            "mo" => MathKind::Operator(Box::new(Operator::new(node))),
            "mtext" => MathKind::Text,
            "mspace" => MathKind::Space(attributes.space()),
            "mpadded" => MathKind::Padded(Box::new(SpaceAttributes {
                lspace: attributes.length(&local_name!("lspace")),
                voffset: attributes.length(&LocalName::from("voffset")),
                ..*attributes.space()
            })),
            "mfrac" => MathKind::Fraction {
                line_thickness: attributes.length(&local_name!("linethickness")),
            },
            "msqrt" => MathKind::SquareRoot,
            "mroot" => MathKind::Root,
            "msub" => MathKind::Subscript,
            "msup" => MathKind::Superscript,
            "msubsup" => MathKind::SubscriptAndSuperscript,
            "mmultiscripts" => MathKind::Multiscripts,
            "mprescripts" => MathKind::Prescripts,
            "munder" => MathKind::Under {
                is_accent: is_accent(local_name!("accentunder")),
            },
            "mover" => MathKind::Over {
                is_accent: is_accent(local_name!("accent")),
            },
            "munderover" => MathKind::UnderAndOver {
                is_accent_under: is_accent(local_name!("accentunder")),
                is_accent: is_accent(local_name!("accent")),
            },
            _ => row,
        }
    }
}

impl MathContainer {
    /// Whether an element with `display: math` only has text in it, which is laid out as usual.
    pub(crate) fn is_plain_token(info: &NodeAndStyleInfo) -> bool {
        info.node.pseudo_element_chain().is_empty()
            && info.node.as_element().is_some_and(|element| {
                matches!(&**element.local_name(), "mi" | "mn" | "ms" | "annotation")
            })
    }

    pub(crate) fn construct(
        context: &LayoutContext,
        info: &NodeAndStyleInfo,
        contents: NonReplacedContents,
        propagated_data: PropagatedBoxTreeData,
    ) -> Self {
        let kind = MathKind::new(info);
        let children = match &kind {
            MathKind::Operator(operator) if operator.text == MINUS => {
                let contents = NonReplacedContents::OfPseudoElement(vec![
                    PseudoElementContentItem::Text(MINUS.to_owned()),
                ]);
                Self::construct_text(context, info, contents, propagated_data)
                    .into_iter()
                    .collect()
            },
            // Nothing in it is shown.
            MathKind::Space(..) => Vec::new(),
            MathKind::Operator(..) | MathKind::Text => {
                Self::construct_text(context, info, contents, propagated_data)
                    .into_iter()
                    .collect()
            }
            _ => Self::construct_children(context, info, contents, propagated_data),
        };
        Self {
            children,
            kind,
            style: info.style.clone(),
        }
    }

    /// The style for the row in a cell, if the cell is an `<mtd>`.
    #[expect(unsafe_code)]
    pub(crate) fn info_for_cell<'dom>(
        context: &LayoutContext,
        info: &NodeAndStyleInfo<'dom>,
    ) -> Option<NodeAndStyleInfo<'dom>> {
        if !info.pseudo_element_chain().is_empty() {
            return None;
        }
        let element = info.node.as_element()?;
        if *element.local_name() != local_name!("mtd") {
            return None;
        }
        // SAFETY: this only reads the name of the element.
        let element = unsafe { element.dangerous_style_element() };
        if *element.namespace() != *ns!(mathml) {
            return None;
        }
        info.with_pseudo_element(context, PseudoElement::ServoAnonymousBox)
    }

    /// The contents of an `<mtd>`, which are in a row too.
    pub(crate) fn construct_cell(
        context: &LayoutContext,
        info: &NodeAndStyleInfo,
        anonymous_info: &NodeAndStyleInfo,
        contents: NonReplacedContents,
        propagated_data: PropagatedBoxTreeData,
    ) -> BlockFormattingContext {
        let container = Self {
            children: Self::construct_children(context, info, contents, propagated_data),
            kind: MathKind::Cell,
            style: anonymous_info.style.clone(),
        };
        let box_slot = anonymous_info.node.box_slot();
        let row = ArcRefCell::new(BlockLevelBox::Independent(
            IndependentFormattingContext::new(
                LayoutBoxBase::new(anonymous_info.into(), anonymous_info.style.clone()),
                IndependentFormattingContextContents::Math(container),
                propagated_data,
            ),
        ));
        box_slot.set(LayoutBox::BlockLevel(row.clone()));
        BlockFormattingContext::from_block_container(
            BlockContainer::BlockLevelBoxes(vec![row]),
            true, /* is_table_cell */
            None, /* textarea_size */
        )
    }

    /// One block with everything that is in a token element.
    fn construct_text(
        context: &LayoutContext,
        info: &NodeAndStyleInfo,
        contents: NonReplacedContents,
        propagated_data: PropagatedBoxTreeData,
    ) -> Option<ArcRefCell<TaffyItemBox>> {
        let anonymous_info = info.with_pseudo_element(context, PseudoElement::ServoAnonymousBox)?;
        let block = BlockFormattingContext::construct(
            context,
            info,
            contents,
            propagated_data,
            false, /* is_list_item */
            false, /* is_table_cell */
        );
        let box_slot = anonymous_info.node.box_slot();
        let item = ArcRefCell::new(TaffyItemBox::new(TaffyItemBoxInner::InFlowBox(
            IndependentFormattingContext::new(
                LayoutBoxBase::new((&anonymous_info).into(), anonymous_info.style.clone()),
                IndependentFormattingContextContents::Flow(block),
                propagated_data,
            ),
        )));
        box_slot.set(LayoutBox::TaffyItemBox(item.clone()));
        Some(item)
    }

    fn construct_children(
        context: &LayoutContext,
        info: &NodeAndStyleInfo,
        contents: NonReplacedContents,
        propagated_data: PropagatedBoxTreeData,
    ) -> Vec<ArcRefCell<TaffyItemBox>> {
        let mut builder = ModernContainerBuilder::new(context, info, propagated_data);
        contents.traverse(context, info, &mut builder);
        let mut items = builder.finish_in_document_order();
        items
            .drain(..)
            .filter_map(|item| {
                let item_box = match item.kind {
                    ModernItemKind::InFlow(context) => {
                        ArcRefCell::new(TaffyItemBox::new(TaffyItemBoxInner::InFlowBox(context)))
                    }
                    ModernItemKind::OutOfFlow(context) => ArcRefCell::new(TaffyItemBox::new(
                        TaffyItemBoxInner::OutOfFlowAbsolutelyPositionedBox(ArcRefCell::new(
                            AbsolutelyPositionedBox::new(context),
                        )),
                    )),
                    ModernItemKind::ReusedBox(LayoutBox::TaffyItemBox(item_box)) => item_box,
                    ModernItemKind::ReusedBox(_) => return None,
                };
                item.box_slot.set(LayoutBox::TaffyItemBox(item_box.clone()));
                Some(item_box)
            })
            .collect()
    }

    pub(crate) fn repair_style(&mut self, new_style: &Arc<ComputedValues>) {
        self.style = new_style.clone();
    }

    #[inline]
    pub(crate) fn layout_style(&self) -> LayoutStyle<'_> {
        LayoutStyle::Default(&self.style)
    }

    pub(crate) fn attached_to_tree(&self, layout_box: WeakLayoutBox) {
        for child in &self.children {
            child.borrow_mut().with_base_mut(|base| {
                base.parent_box.replace(layout_box.clone());
            });
        }
    }

    pub(crate) fn subtree_size(&self) -> usize {
        self.children
            .iter()
            .map(|child| child.borrow().with_base(|base| base.subtree_size()))
            .sum()
    }
}

/// What a formula paints itself: fraction bars, and glyphs that were made longer. Everything is
/// relative to the content box.
#[derive(Clone, Debug, Default, MallocSizeOf)]
pub(crate) struct MathDrawing {
    #[ignore_malloc_size_of = "Small"]
    pub bars: Vec<PhysicalRect<Au>>,
    #[ignore_malloc_size_of = "Small"]
    pub glyphs: Vec<DrawnGlyphs>,
    /// How much a large operator leans out of its box.
    pub italics_correction: Au,
}

#[derive(Clone, Debug)]
pub(crate) struct DrawnGlyphs {
    pub font: FontInstanceKey,
    pub rect: PhysicalRect<Au>,
    /// Where the pieces begin, from the top left corner of `rect`.
    pub pieces: Vec<(u32, f32, f32)>,
}
