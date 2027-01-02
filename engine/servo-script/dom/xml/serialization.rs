/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/. */

//! Sanderling: writes nodes as XML, with the namespaces they are in.
//!
//! <https://w3c.github.io/DOM-Parsing/#xml-serialization>

use html5ever::{Namespace, ns};
use js::context::JSContext;

use crate::dom::bindings::codegen::Bindings::HTMLTemplateElementBinding::HTMLTemplateElementMethods;
use crate::dom::bindings::codegen::Bindings::NodeBinding::NodeMethods;
use crate::dom::bindings::error::{Error, Fallible};
use crate::dom::bindings::inheritance::{Castable, CharacterDataTypeId, NodeTypeId, TextTypeId};
use crate::dom::bindings::root::{Dom, DomRoot};
use crate::dom::bindings::str::DOMString;
use crate::dom::bindings::xmlname::matches_name_production;
use crate::dom::characterdata::CharacterData;
use crate::dom::documenttype::DocumentType;
use crate::dom::element::Element;
use crate::dom::html::htmltemplateelement::HTMLTemplateElement;
use crate::dom::node::Node;
use crate::dom::processinginstruction::{ProcessingInstruction, is_xml_char};

/// Writes `node`, or only what is in it. With `well_formed`, fails for anything that could not
/// be read again.
pub(crate) fn serialize_as_xml(
    cx: &mut JSContext,
    node: &Node,
    only_children: bool,
    well_formed: bool,
) -> Fallible<DOMString> {
    let mut writer = Writer {
        output: String::new(),
        prefixes: vec![(ns!(xml), "xml".to_owned())],
        next_prefix: 1,
        well_formed,
    };
    rooted_vec!(let mut open);
    if only_children {
        open.push(OpenNode::contents_of(
            cx,
            node,
            ns!(),
            None,
            writer.prefixes.len(),
        ));
    } else if let Some(contents) = writer.write_node(cx, node, &ns!())? {
        open.push(contents);
    }
    // The tree can be deeper than the stack allows, so this doesn't recurse.
    loop {
        let Some(last) = open.last_mut() else {
            break;
        };
        let Some(child) = last.next.take().map(|next| DomRoot::from_ref(&*next)) else {
            if let Some(name) = &last.name {
                writer.output.push_str("</");
                writer.output.push_str(name);
                writer.output.push('>');
            }
            writer.prefixes.truncate(last.prefixes);
            open.pop();
            continue;
        };
        last.next = child.GetNextSibling().map(|next| next.as_traced());
        let namespace = last.namespace.clone();
        if let Some(contents) = writer.write_node(cx, &child, &namespace)? {
            open.push(contents);
        }
    }
    Ok(DOMString::from(writer.output))
}

/// A node whose children are being written.
#[derive(JSTraceable, MallocSizeOf)]
#[cfg_attr(crown, crown::unrooted_must_root_lint::must_root)]
struct OpenNode {
    next: Option<Dom<Node>>,
    /// The default namespace for the children.
    #[no_trace]
    namespace: Namespace,
    /// The name in the end tag.
    name: Option<String>,
    /// How many prefixes were known outside of this node.
    prefixes: usize,
}

impl OpenNode {
    fn contents_of(
        cx: &mut JSContext,
        node: &Node,
        namespace: Namespace,
        name: Option<String>,
        prefixes: usize,
    ) -> Self {
        let next = match node.downcast::<HTMLTemplateElement>() {
            Some(template) => template.Content(cx).upcast::<Node>().GetFirstChild(),
            None => node.GetFirstChild(),
        };
        Self {
            next: next.map(|next| next.as_traced()),
            namespace,
            name,
            prefixes,
        }
    }
}

struct Writer {
    output: String,
    /// The namespace prefixes that are declared here, the nearest last.
    prefixes: Vec<(Namespace, String)>,
    next_prefix: usize,
    well_formed: bool,
}

fn not_well_formed(what: &str) -> Error {
    Error::InvalidState(Some(format!("This cannot be written as XML: {what}")))
}

impl Writer {
    fn ensure(&self, is_fine: impl FnOnce() -> bool, what: &str) -> Fallible<()> {
        if self.well_formed && !is_fine() {
            return Err(not_well_formed(what));
        }
        Ok(())
    }

    fn has_prefix(&self, namespace: &Namespace, prefix: &str) -> bool {
        self.prefixes
            .iter()
            .any(|known| known.0 == *namespace && known.1 == prefix)
    }

    /// <https://w3c.github.io/DOM-Parsing/#dfn-retrieving-a-preferred-prefix-string>
    fn preferred_prefix(&self, namespace: &Namespace, preferred: Option<&str>) -> Option<String> {
        if let Some(preferred) = preferred &&
            self.has_prefix(namespace, preferred)
        {
            return Some(preferred.to_owned());
        }
        self.prefixes
            .iter()
            .rev()
            .find(|known| known.0 == *namespace)
            .map(|known| known.1.clone())
    }

    /// <https://w3c.github.io/DOM-Parsing/#dfn-generating-a-prefix>
    fn generate_prefix(&mut self, namespace: &Namespace) -> String {
        let prefix = format!("ns{}", self.next_prefix);
        self.next_prefix += 1;
        self.prefixes.push((namespace.clone(), prefix.clone()));
        prefix
    }

    fn write_declaration(&mut self, prefix: Option<&str>, namespace: &str) {
        self.output.push_str(" xmlns");
        if let Some(prefix) = prefix {
            self.output.push(':');
            self.output.push_str(prefix);
        }
        self.write_value(namespace);
    }

    fn write_value(&mut self, value: &str) {
        self.output.push_str("=\"");
        for c in value.chars() {
            match c {
                '&' => self.output.push_str("&amp;"),
                '<' => self.output.push_str("&lt;"),
                '>' => self.output.push_str("&gt;"),
                '"' => self.output.push_str("&quot;"),
                '\t' => self.output.push_str("&#9;"),
                '\n' => self.output.push_str("&#10;"),
                '\r' => self.output.push_str("&#13;"),
                c => self.output.push(c),
            }
        }
        self.output.push('"');
    }

    /// Writes a node, or the start of it if something is in it.
    fn write_node(
        &mut self,
        cx: &mut JSContext,
        node: &Node,
        inherited: &Namespace,
    ) -> Fallible<Option<OpenNode>> {
        match node.type_id() {
            NodeTypeId::Element(_) => {
                if let Some(element) = node.downcast::<Element>() {
                    return self.write_element(cx, element, inherited);
                }
            },
            NodeTypeId::Document(_) | NodeTypeId::DocumentFragment(_) => {
                if node.is::<crate::dom::document::Document>() {
                    self.ensure(
                        || node.children().any(|child| child.is::<Element>()),
                        "the document has no root element",
                    )?;
                }
                return Ok(Some(OpenNode::contents_of(
                    cx,
                    node,
                    inherited.clone(),
                    None,
                    self.prefixes.len(),
                )));
            },
            NodeTypeId::DocumentType => {
                if let Some(doctype) = node.downcast::<DocumentType>() {
                    self.write_doctype(doctype)?;
                }
            },
            NodeTypeId::CharacterData(kind) => {
                let Some(characters) = node.downcast::<CharacterData>() else {
                    return Ok(None);
                };
                let data = characters.data();
                self.ensure(
                    || data.chars().all(is_xml_char),
                    "a character is not allowed",
                )?;
                match kind {
                    CharacterDataTypeId::Text(TextTypeId::CDATASection) => {
                        self.output.push_str("<![CDATA[");
                        self.output.push_str(&data);
                        self.output.push_str("]]>");
                    },
                    CharacterDataTypeId::Text(_) => {
                        for c in data.chars() {
                            match c {
                                '&' => self.output.push_str("&amp;"),
                                '<' => self.output.push_str("&lt;"),
                                '>' => self.output.push_str("&gt;"),
                                c => self.output.push(c),
                            }
                        }
                    },
                    CharacterDataTypeId::Comment => {
                        self.ensure(
                            || !data.contains("--") && !data.ends_with('-'),
                            "a comment has \"--\" in it",
                        )?;
                        self.output.push_str("<!--");
                        self.output.push_str(&data);
                        self.output.push_str("-->");
                    },
                    CharacterDataTypeId::ProcessingInstruction => {
                        let Some(instruction) = node.downcast::<ProcessingInstruction>() else {
                            return Ok(None);
                        };
                        let target = instruction.target().str();
                        self.ensure(
                            || {
                                !target.contains(':') &&
                                    !target.eq_ignore_ascii_case("xml") &&
                                    !data.contains("?>")
                            },
                            "a processing instruction is not written correctly",
                        )?;
                        self.output.push_str("<?");
                        self.output.push_str(&target);
                        self.output.push(' ');
                        self.output.push_str(&data);
                        self.output.push_str("?>");
                    },
                }
            },
            NodeTypeId::Attr => {},
        }
        Ok(None)
    }

    /// <https://w3c.github.io/DOM-Parsing/#xml-serializing-a-documenttype-node>
    fn write_doctype(&mut self, doctype: &DocumentType) -> Fallible<()> {
        let public_id = doctype.public_id().str();
        let system_id = doctype.system_id().str();
        self.ensure(
            || {
                public_id
                    .chars()
                    .all(|c| c.is_ascii_alphanumeric() || " \r\n-'()+,./:=?;!*#@$_%".contains(c)) &&
                    system_id.chars().all(is_xml_char) &&
                    !(system_id.contains('"') && system_id.contains('\''))
            },
            "the document type has an identifier that is not allowed",
        )?;
        self.output.push_str("<!DOCTYPE ");
        self.output.push_str(&doctype.name().str());
        if !public_id.is_empty() {
            self.output.push_str(" PUBLIC \"");
            self.output.push_str(&public_id);
            self.output.push('"');
        } else if !system_id.is_empty() {
            self.output.push_str(" SYSTEM");
        }
        if !system_id.is_empty() {
            self.output.push_str(" \"");
            self.output.push_str(&system_id);
            self.output.push('"');
        }
        self.output.push('>');
        Ok(())
    }

    /// <https://w3c.github.io/DOM-Parsing/#xml-serializing-an-element-node>
    fn write_element(
        &mut self,
        cx: &mut JSContext,
        element: &Element,
        inherited: &Namespace,
    ) -> Fallible<Option<OpenNode>> {
        let node = element.upcast::<Node>();
        let namespace = element.namespace();
        let local_name: &str = element.local_name();
        self.ensure(
            || !local_name.contains(':') && matches_name_production(local_name),
            "an element has a name that is not allowed",
        )?;

        // > record the namespace information
        let outer_prefixes = self.prefixes.len();
        let mut declared: Vec<(String, Namespace)> = Vec::new();
        let mut default_namespace: Option<Namespace> = None;
        for attribute in element.attrs().borrow().iter() {
            if *attribute.namespace() != ns!(xmlns) {
                continue;
            }
            let value = Namespace::from(&**attribute.value());
            if attribute.prefix().is_none() {
                default_namespace = Some(value);
                continue;
            }
            let prefix: &str = attribute.local_name();
            if value == ns!(xml) || self.has_prefix(&value, prefix) {
                continue;
            }
            self.prefixes.push((value.clone(), prefix.to_owned()));
            declared.push((prefix.to_owned(), value));
        }

        let mut inner = inherited.clone();
        let mut ignores_default = false;
        let qualified_name;
        self.output.push('<');
        if inherited == namespace {
            ignores_default = default_namespace.is_some();
            qualified_name = if *namespace == ns!(xml) {
                format!("xml:{local_name}")
            } else {
                local_name.to_owned()
            };
            self.output.push_str(&qualified_name);
        } else {
            let prefix = element.prefix().as_ref().map(|prefix| prefix.to_string());
            let prefix = prefix.filter(|prefix| !prefix.is_empty());
            let mut candidate = self.preferred_prefix(namespace, prefix.as_deref());
            if prefix.as_deref() == Some("xmlns") {
                self.ensure(|| false, "an element has the prefix \"xmlns\"")?;
                candidate = prefix.clone();
            }
            // Nothing can be declared to mean "no namespace" but the default.
            if *namespace == ns!() {
                candidate = None;
            }
            if let Some(candidate) = candidate {
                qualified_name = format!("{candidate}:{local_name}");
                self.output.push_str(&qualified_name);
                if let Some(default) = &default_namespace &&
                    *default != ns!(xml)
                {
                    inner = default.clone();
                }
            } else if let Some(mut prefix) = prefix.filter(|_| *namespace != ns!()) {
                if declared.iter().any(|known| known.0 == prefix) {
                    prefix = self.generate_prefix(namespace);
                } else {
                    self.prefixes.push((namespace.clone(), prefix.clone()));
                }
                qualified_name = format!("{prefix}:{local_name}");
                self.output.push_str(&qualified_name);
                self.write_declaration(Some(&prefix), namespace);
                if let Some(default) = &default_namespace {
                    inner = default.clone();
                }
            } else {
                qualified_name = local_name.to_owned();
                self.output.push_str(&qualified_name);
                inner = namespace.clone();
                if default_namespace.as_ref() != Some(namespace) {
                    ignores_default = true;
                    self.write_declaration(None, namespace);
                }
            }
        }

        self.write_attributes(element, &declared, ignores_default)?;

        let is_html = *namespace == ns!(html);
        let is_empty = match node.downcast::<HTMLTemplateElement>() {
            Some(template) => !template.Content(cx).upcast::<Node>().HasChildNodes(),
            None => !node.HasChildNodes(),
        };
        if is_empty {
            if !is_html {
                self.output.push_str("/>");
            } else if is_void(local_name) {
                self.output.push_str(" />");
            } else {
                self.output.push_str("></");
                self.output.push_str(&qualified_name);
                self.output.push('>');
            }
            self.prefixes.truncate(outer_prefixes);
            return Ok(None);
        }
        self.output.push('>');
        Ok(Some(OpenNode::contents_of(
            cx,
            node,
            inner,
            Some(qualified_name),
            outer_prefixes,
        )))
    }

    /// <https://w3c.github.io/DOM-Parsing/#dfn-xml-serialization-of-the-attributes>
    fn write_attributes(
        &mut self,
        element: &Element,
        declared: &[(String, Namespace)],
        ignores_default: bool,
    ) -> Fallible<()> {
        for attribute in element.attrs().borrow().iter() {
            let namespace = attribute.namespace();
            let local_name: &str = attribute.local_name();
            let value = attribute.value();
            let value: &str = &value;
            let prefix = attribute.prefix().map(|prefix| prefix.to_string());
            let mut written_prefix = None;
            if *namespace == ns!(xmlns) {
                if *value == *ns!(xml) {
                    continue;
                }
                if prefix.is_none() {
                    if ignores_default {
                        continue;
                    }
                } else {
                    let is_declared_here = declared
                        .iter()
                        .any(|known| known.0 == local_name && *known.1 == *value);
                    if !is_declared_here && self.has_prefix(&Namespace::from(value), local_name) {
                        continue;
                    }
                    self.ensure(|| !value.is_empty(), "a prefix stands for no namespace")?;
                    written_prefix = Some("xmlns".to_owned());
                }
                self.ensure(
                    || *value != *ns!(xmlns),
                    "the namespace of declarations is declared",
                )?;
            } else if *namespace != ns!() {
                written_prefix = self.preferred_prefix(namespace, prefix.as_deref());
                if written_prefix.is_none() {
                    // Other browsers keep the prefix if nothing else is declared.
                    let kept = prefix.filter(|prefix| {
                        declared.is_empty() &&
                            prefix != "xmlns" &&
                            !self.prefixes.iter().any(|known| known.1 == *prefix)
                    });
                    let prefix = match kept {
                        Some(prefix) => {
                            self.prefixes.push((namespace.clone(), prefix.clone()));
                            prefix
                        },
                        None => self.generate_prefix(namespace),
                    };
                    self.write_declaration(Some(&prefix), namespace);
                    written_prefix = Some(prefix);
                }
            } else if local_name == "xmlns" {
                // It would be read as a declaration, which it isn't.
                continue;
            }
            self.ensure(
                || {
                    !local_name.contains(':') &&
                        matches_name_production(local_name) &&
                        value.chars().all(is_xml_char)
                },
                "an attribute is not allowed",
            )?;
            self.output.push(' ');
            if let Some(prefix) = written_prefix {
                self.output.push_str(&prefix);
                self.output.push(':');
            }
            self.output.push_str(local_name);
            self.write_value(value);
        }
        Ok(())
    }
}

/// The HTML elements that are written without an end tag.
fn is_void(local_name: &str) -> bool {
    matches!(
        local_name,
        "area" |
            "base" |
            "basefont" |
            "bgsound" |
            "br" |
            "col" |
            "embed" |
            "frame" |
            "hr" |
            "img" |
            "input" |
            "keygen" |
            "link" |
            "menuitem" |
            "meta" |
            "param" |
            "source" |
            "track" |
            "wbr"
    )
}
