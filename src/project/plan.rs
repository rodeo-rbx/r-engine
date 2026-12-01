//! Model plans: a decoded model converted once (ConvertLune's structure and property values) into an
//! immutable form that engines make instances from, all at once ([`ModelPlan::instantiate`]) or as
//! scripts look at them ([`ModelPlan::instantiate_lazy`]).
//!
//! A plan is a few flat arrays (its nodes, their properties, the distinct values, the text of names
//! and strings, attributes, tags and unmodeled values) and holds no shared pointers: a process that
//! keeps plans between runs (an `r-engine serve` worker) keeps them in a few large blocks the allocator can
//! hand back whole (the many small blocks a converted model used to be pinned partly free pages long
//! after the decoded file was freed), and a plan converted on a decoding thread moves to the thread
//! that makes it (`Send + Sync`). Instances made of a plan get their own values; strings and names
//! are made once per instantiation.

use std::{rc::Rc, sync::Arc};

use rbx_dom_weak::{
    WeakDom,
    types::{self as dom, Ref, Variant},
};
use rustc_hash::FxHashMap;

#[doc(hidden)]
pub mod codec {
    pub use r_engine_project::project::plan::codec::*;
    #[doc(hidden)]
    pub mod in_engine;
    #[allow(unused_imports)]
    pub(crate) use r_engine_project::project::plan::store::{Array, Mapping};
    #[allow(unused_imports)]
    pub(crate) use crate::project::plan::ModelPlan;
    #[allow(unused_imports)]
    pub(crate) use r_engine_project::project::plan::in_project::UnmodeledTable;
}
#[doc(hidden)]
pub use r_engine_project::project::plan::store;

#[cfg(feature = "bundles")]
pub(crate) use store::Mapping;
use store::Array;

use super::dom_enum_value;
use crate::{
    ClassId, Engine, InstanceId, K, NameId, Reflection, State, dom::{Props, flags}, instance as core,
    derived::in_base::part_color, reflection::{EnumItemId, KClass, Limits}, services::{self, body_colors::in_project as body_colors},
    value::{self, Str, Value},
};

#[doc(hidden)]
pub mod in_project {
    pub use r_engine_project::project::plan::in_project::*;
    pub use super::in_engine::{Texts, made_or_nil};

    #[doc(hidden)]
    pub fn plan_val(reflection: &crate::Reflection, text: &mut Text, floats: &mut Vec<f32>, others: &mut Distinct<FlatVariant>, key: &mut Vec<u8>, variant: &super::Variant) -> Option<PlanVal> {
        decoded_plan_val(reflection, text, floats, others, key, variant)
    }
}
pub(crate) mod in_engine;
use in_project::{
    ConvertMemo, Converted, Distinct, FlatVariant, NODE_REF, NO_EXTRA, NO_PARENT, Placing, PlanAttribute,
    PlanExtra, PropertyPlan, RawAttribute, RawVal, Text, UNMADE, UnmodeledValue, full_dom_name, made_or_nil,
    plan_val,
};
pub use in_project::{Given, Texts, Unmodeled};
#[doc(hidden)]
pub use in_project::{PlanNode, PlanVal, Prop, Span, UnmodeledEntry, UnmodeledTable, value_key, variant_key};

/// A decoded model converted once (ConvertLune's structure and property values), to be made as
/// engine instances any number of times on any thread ([`ModelPlan::instantiate`]): a process that
/// runs many engines converts a model file once.
#[derive(Debug)]
pub struct ModelPlan {
    #[doc(hidden)]
    pub nodes: Array<PlanNode>,
    /// (property, value) of every node: an index into `values`, or [`NODE_REF`] and a node
    #[doc(hidden)]
    pub props: Array<Prop>,
    /// The distinct property values
    values: Array<RawVal>,
    /// The distinct values of other datatypes ([`PlanVal::Other`])
    others: Box<[FlatVariant]>,
    /// Sequences' keypoints
    floats: Array<f32>,
    /// Names, strings, sources
    text: Array<u8>,
    attributes: Array<RawAttribute>,
    tags: Array<Span>,
    extras: Array<PlanExtra>,
    /// What the model file held that the engine does not model, kept to write instances back out
    #[doc(hidden)]
    pub unmodeled: Arc<UnmodeledTable>,
    /// Unknown classes imported as Folder, reported by each instantiation
    warnings: Vec<String>,
    /// The nodes with tags (a lazy import makes them at once: CollectionService finds them)
    tagged: Array<u32>,
    /// Whether a node references one under another root (a lazy import then makes everything at
    /// once: a reference that keeps its target alive must exist before scripts can drop the target)
    cross_root: bool,
    /// `cross_root` over the children of the first root, each with its subtree, or the root itself:
    /// what an import that makes those children at once (a folder bundle's, a loose bundle's
    /// members) goes by
    cross_member: bool,
}

/// What a character's BodyColors writes to its body parts as Studio loads the file: each such part's node and its Color
/// (services/body_colors.rs: the parts and the Humanoid before the BodyColors among the Model's children).
fn limb_colors(reflection: &Reflection, model: &WeakDom, nodes: &[PlanNode], order: &[Ref]) -> FxHashMap<u32, dom::Color3> {
    let mut colors = FxHashMap::default();
    let Some(class) = reflection.class_id("BodyColors") else { return colors };
    // (each Model's last one, which writes every part an earlier one does, and the Model's children before it)
    let mut models: FxHashMap<u32, (u32, Vec<u32>)> = FxHashMap::default();
    for (index, node) in nodes.iter().enumerate().filter(|(_, node)| node.class == class) {
        if let Some(parent) = node.parent().filter(|&parent| reflection.is_k(nodes[parent as usize].class, KClass::Model)) {
            models.entry(parent).or_default().0 = index as u32;
        }
    }
    if models.is_empty() {
        return colors;
    }
    for (index, node) in nodes.iter().enumerate() {
        if let Some((last, before)) = node.parent().and_then(|parent| models.get_mut(&parent))
            && (index as u32) < *last
        {
            before.push(index as u32);
        }
    }
    let source = |index: u32| model.get_by_ref(order[index as usize]).expect("model instance");
    for (last, before) in models.values() {
        let Some(&humanoid) = before.iter().find(|&&child| reflection.is_k(nodes[child as usize].class, KClass::Humanoid)) else { continue };
        let r15 = matches!(source(humanoid).properties.get(&rbx_dom_weak::ustr("RigType")), Some(Variant::Enum(item)) if item.to_u32() == 1);
        for (part, color) in body_colors::limbs(before.iter().map(|&child| (child, source(child).name.as_bytes())), r15) {
            if reflection.is_k(nodes[part as usize].class, KClass::BasePart)
                && let Some(color) = body_colors::stored(source(*last), color)
            {
                colors.insert(part, part_color(color));
            }
        }
    }
    colors
}

impl ModelPlan {
    /// ConvertLune's conversion of `roots` of a decoded model (and their descendants).
    pub fn new(reflection: &Reflection, model: &WeakDom, roots: &[Ref]) -> ModelPlan {
        let folder = reflection.class_id("Folder").expect("Folder");
        let mut memo = ConvertMemo::default();
        let mut nodes: Vec<PlanNode> = Vec::new();
        let mut order: Vec<Ref> = Vec::new();
        let mut indices: FxHashMap<Ref, u32> = FxHashMap::default();
        let mut warnings = Vec::new();
        let mut text = Text::default();
        let mut floats: Vec<f32> = Vec::new();
        let mut unmodeled_text = Text::default();
        let mut unmodeled_floats: Vec<f32> = Vec::new();
        // Structure first (preorder, as ConvertLune recurses), then properties (refs resolved)
        let mut stack: Vec<(Ref, u32)> = roots.iter().rev().map(|&root| (root, NO_PARENT)).collect();
        while let Some((referent, parent)) = stack.pop() {
            let source = model.get_by_ref(referent).expect("model instance");
            let known = *memo.classes.entry(source.class).or_insert_with(|| reflection.class_id(source.class.as_str()));
            let class = known.unwrap_or_else(|| {
                let full = full_dom_name(model, referent);
                warnings.push(format!("snapshot: unknown class {} ({full}); imported as Folder", source.class));
                folder
            });
            let index = nodes.len() as u32;
            let name = text.add(crate::value::cut_name(source.name.as_bytes()));
            nodes.push(PlanNode { class, parent, end: index + 1, name, props: Span::default(), unmodeled: Span::default(), extra: NO_EXTRA, refs: 0 });
            indices.insert(referent, index);
            order.push(referent);
            stack.extend(source.children().iter().rev().map(|&child| (child, index)));
        }
        let limb_colors = limb_colors(reflection, model, &nodes, &order);
        let body_colors_class = reflection.class_id("BodyColors");
        let mut values: Distinct<PlanVal> = Distinct::default();
        let mut shared: Distinct<FlatVariant> = Distinct::default();
        let mut others: Distinct<FlatVariant> = Distinct::default();
        let mut props: Vec<Prop> = Vec::new();
        let mut attributes: Vec<(Span, PlanAttribute)> = Vec::new();
        let mut tags: Vec<Span> = Vec::new();
        let mut extras: Vec<PlanExtra> = Vec::new();
        let mut unmodeled: Vec<UnmodeledEntry> = Vec::new();
        let mut key = Vec::new();
        let mut own: Vec<(NameId, Converted)> = Vec::new();
        let (attributes_key, tags_key, source_key) = (rbx_dom_weak::ustr("Attributes"), rbx_dom_weak::ustr("Tags"), rbx_dom_weak::ustr("Source"));
        for (index, referent) in order.into_iter().enumerate() {
            let source = model.get_by_ref(referent).expect("model instance");
            let class = nodes[index].class;
            own.clear();
            let unmodeled_start = unmodeled.len() as u32;
            for (&name, variant) in &source.properties {
                let name_id = match memo.plan(reflection, class, name) {
                    PropertyPlan::Skip => continue,
                    PropertyPlan::Unmodeled => {
                        // kept for writing the instance back out (references are the file's own)
                        let value = match variant {
                            Variant::Ref(_) => continue,
                            Variant::UniqueId(id) => UnmodeledValue::Id(*id),
                            other => {
                                let shareable = variant_key(other, &mut key);
                                UnmodeledValue::Shared(shared.add(shareable.then_some(key.as_slice()), || FlatVariant::new(other, &mut unmodeled_text, &mut unmodeled_floats)))
                            }
                        };
                        unmodeled.push(UnmodeledEntry::new(unmodeled_text.add(name.as_str().as_bytes()), &value));
                        continue;
                    }
                    PropertyPlan::Modeled(name_id) => name_id,
                };
                let converted = match variant {
                    Variant::Ref(target) => indices.get(target).map(|&target| Converted::Instance(target)),
                    Variant::Enum(item) => memo.enum_value(reflection, source.class, name, item.to_u32()).map(|item| Converted::Value(PlanVal::EnumItem(item))),
                    // (a ViewportFrame.LightDirection of next to no length is its default from a file too: Studio 0.751, a place that
                    // stores 0, 0.001 and 0.003, on its server and its client)
                    Variant::Vector3(v)
                        if Limits::Direction.direction([v.x, v.y, v.z]) == [-1.0; 3]
                            && reflection.class_property(class, name_id).is_some_and(|info| info.limits == Limits::Direction) =>
                    {
                        Some(Converted::Value(PlanVal::Vector3(rbx_dom_weak::types::Vector3::new(-1.0, -1.0, -1.0))))
                    }
                    other => plan_val(reflection, &mut text, &mut floats, &mut others, &mut key, other).map(Converted::Value),
                };
                if let Some(converted) = converted {
                    own.push((name_id, converted));
                }
            }
            // string asset ids read from their Content sibling (Reflection::content_sibling) when the
            // file stores none or an empty one: newer files keep only AnimationContent, MeshContent, ...
            for sibling in memo.content(reflection, class).iter() {
                let stored = match source.properties.get(&sibling.name) {
                    Some(Variant::ContentId(id)) => !id.as_str().is_empty(),
                    Some(Variant::String(id)) => !id.is_empty(),
                    Some(Variant::Int64(id)) => *id != 0,
                    Some(_) => true,
                    None => false,
                };
                if stored {
                    continue;
                }
                if let Some(Variant::Content(content)) = source.properties.get(&sibling.content)
                    && let Some(uri) = content.as_uri()
                {
                    let value = if sibling.number {
                        // (Int64ToContent's `rbxassetid://<id>`; a uri of any other form is no asset number)
                        match uri.strip_prefix("rbxassetid://").and_then(|id| id.parse::<i64>().ok()) {
                            Some(id) => Converted::Value(PlanVal::Number(id as f64)),
                            None => continue,
                        }
                    } else {
                        Converted::Value(PlanVal::Text(text.add(uri.as_bytes())))
                    };
                    match own.iter_mut().find(|(n, _)| *n == sibling.id) {
                        Some(entry) => entry.1 = value,
                        None => own.push((sibling.id, value)),
                    }
                }
            }
            // (a SpecialMesh's TextureId comes after its MeshType in a file: derived::copied_file_mesh)
            let texture = K::TextureId as NameId;
            if own.iter().any(|(name, value)| *name == texture && matches!(value, Converted::Value(PlanVal::Text(id)) if id.len > 0))
                && let Some(Value::EnumItem(file_mesh)) = crate::derived::file_mesh(reflection, class, texture)
            {
                own.retain(|(name, _)| *name != K::MeshType as NameId);
                own.push((K::MeshType as NameId, Converted::Value(PlanVal::EnumItem(file_mesh))));
            }
            // (a BodyColors of an older file, with brick colours alone: its Color3s are theirs)
            if Some(class) == body_colors_class {
                for (color, name) in body_colors::COLORS.into_iter().enumerate() {
                    if !own.iter().any(|(held, _)| *held == name as NameId)
                        && let Some(color) = body_colors::held(source, color)
                    {
                        own.push((name as NameId, Converted::Value(PlanVal::Color3(color))));
                    }
                }
            }
            if let Some(&color) = limb_colors.get(&(index as u32)) {
                own.retain(|(name, _)| *name != K::Color as NameId);
                own.push((K::Color as NameId, Converted::Value(PlanVal::Color3(color))));
            }
            // (sorted by name, as storing them one by one leaves them)
            crate::sort::by_key(&mut own, |(name, _)| *name);
            // (a file that names a constrained value's Value and `value`)
            own.dedup_by_key(|(name, _)| *name);
            let props_start = props.len() as u32;
            let mut refs = false;
            for (name, converted) in own.drain(..) {
                let slot = match converted {
                    Converted::Instance(target) => {
                        refs = true;
                        NODE_REF | target
                    }
                    Converted::Value(value) => {
                        let shareable = value_key(&value, &mut key);
                        values.add(shareable.then_some(key.as_slice()), || value)
                    }
                };
                props.push(Prop { name, value: slot });
            }
            let attributes_start = attributes.len() as u32;
            if let Some(Variant::Attributes(list)) = source.properties.get(&attributes_key) {
                for (name, variant) in list.iter() {
                    let converted = match variant {
                        Variant::Ref(target) => indices.get(target).map(|&target| PlanAttribute::Instance(target)),
                        Variant::Enum(item) => match dom_enum_value(reflection, source.class.as_str(), name, item.to_u32()) {
                            Some(Value::EnumItem(item)) => Some(PlanAttribute::Value(PlanVal::EnumItem(item))),
                            _ => None,
                        },
                        // (an attribute holding an enum item names its enum: a client reads it as that item, `rojo build` 7.6.1 writes one)
                        Variant::EnumItem(item) => reflection.enum_id(&item.ty).and_then(|id| reflection.enums[id as usize].by_value.get(&(item.value as i64)).copied()).map(|item| PlanAttribute::Value(PlanVal::EnumItem(item))),
                        other => plan_val(reflection, &mut text, &mut floats, &mut others, &mut key, other).map(PlanAttribute::Value),
                    };
                    if let Some(value) = converted {
                        attributes.push((text.add(name.as_bytes()), value));
                    }
                }
            }
            let tags_start = tags.len() as u32;
            match source.properties.get(&tags_key) {
                Some(Variant::Tags(list)) => tags.extend(list.iter().map(|tag| text.add(tag.as_bytes()))),
                // (a newer Studio writes Tags as a SharedString, which project::decode_model then reads
                // as one: the same NUL-separated names; uploaded assets can hold them so)
                Some(Variant::SharedString(names)) => tags.extend(names.data().split(|&byte| byte == 0).filter(|name| !name.is_empty()).map(|name| text.add(name))),
                _ => {}
            }
            // (a tag a file holds twice is one tag: a 0.747 server and client give `b, a, b` as a and b, and one RemoveTag removes it;
            // the first of each kept, a tag's text being one span)
            let mut kept = tags_start as usize;
            for index in tags_start as usize..tags.len() {
                let tag = tags[index];
                if !tags[tags_start as usize..kept].contains(&tag) {
                    tags[kept] = tag;
                    kept += 1;
                }
            }
            tags.truncate(kept);
            let code = match source.properties.get(&source_key) {
                // (an empty Source is a script's source too: a ModuleScript of none runs and returns nothing, which require raises as
                // "Module code did not return exactly one value", as a Studio 0.751 play test's client and server do for a template
                // with an empty Source: tools/parity/probes/script_env.luau `empty`)
                Some(Variant::String(code)) if memo.script(reflection, class) => Some(text.add(code.as_bytes())),
                _ => None,
            };
            let node = &mut nodes[index];
            node.props = Span { start: props_start, len: props.len() as u32 - props_start };
            node.unmodeled = Span { start: unmodeled_start, len: unmodeled.len() as u32 - unmodeled_start };
            node.refs = refs as u32;
            let extra = PlanExtra::new(
                Span { start: attributes_start, len: attributes.len() as u32 - attributes_start },
                Span { start: tags_start, len: tags.len() as u32 - tags_start },
                code,
            );
            if extra.attributes.len > 0 || extra.tags.len > 0 || extra.code().is_some() {
                node.extra = extras.len() as u32;
                extras.push(extra);
            }
        }
        // (preorder: a subtree ends where its last descendant's does)
        for index in (0..nodes.len()).rev() {
            if let Some(parent) = nodes[index].parent() {
                let end = nodes[index].end;
                let parent = &mut nodes[parent as usize];
                parent.end = parent.end.max(end);
            }
        }
        let tagged: Vec<u32> = nodes.iter().enumerate().filter(|(_, node)| node.extra != NO_EXTRA && extras[node.extra as usize].tags.len > 0).map(|(index, _)| index as u32).collect();
        let mut root_of: Vec<u32> = Vec::with_capacity(nodes.len());
        for (index, node) in nodes.iter().enumerate() {
            let root = node.parent().map_or(index as u32, |parent| root_of[parent as usize]);
            root_of.push(root);
        }
        let references = |index: usize| {
            let node = &nodes[index];
            let props = props[node.props.range()].iter().filter(|prop| prop.value & NODE_REF != 0).map(|prop| prop.value & !NODE_REF);
            let own = if node.extra != NO_EXTRA { &attributes[extras[node.extra as usize].attributes.range()] } else { &[][..] };
            props.chain(own.iter().filter_map(|(_, value)| match value {
                PlanAttribute::Instance(target) => Some(*target),
                PlanAttribute::Value(_) => None,
            }))
        };
        let cross_root = (0..nodes.len()).any(|index| references(index).any(|target| root_of[target as usize] != root_of[index]));
        // (the same over the children of the first root, each with its subtree)
        let mut member_of: Vec<u32> = Vec::with_capacity(nodes.len());
        for (index, node) in nodes.iter().enumerate() {
            let member = match node.parent() {
                None | Some(0) => index as u32,
                Some(parent) => member_of[parent as usize],
            };
            member_of.push(member);
        }
        let first_end = nodes.first().map_or(0, |node| node.end as usize);
        let cross_member = (1..first_end).any(|index| references(index).any(|target| member_of[target as usize] != member_of[index]));
        ModelPlan {
            nodes: nodes.into(),
            props: props.into(),
            values: values.items.iter().map(RawVal::new).collect::<Vec<_>>().into(),
            others: others.items.into(),
            floats: floats.into(),
            text: text.bytes.into(),
            attributes: attributes.iter().map(|(name, attribute)| RawAttribute::new(*name, attribute)).collect::<Vec<_>>().into(),
            tags: tags.into(),
            extras: extras.into(),
            unmodeled: Arc::new(UnmodeledTable { entries: unmodeled.into(), values: shared.items.into(), text: unmodeled_text.bytes.into(), floats: unmodeled_floats.into() }),
            warnings,
            tagged: tagged.into(),
            cross_root,
            cross_member,
        }
    }

    /// The plan copied into blocks of their exact sizes, made now: a plan converted while its
    /// decoded file was alive sits among that file's freed blocks (and in blocks grown by doubling),
    /// which keeps whole pages of the converting thread's heap committed after the file is freed.
    /// Call it after freeing the decoded file.
    pub fn compacted(self) -> ModelPlan {
        fn copy<T: Clone>(items: &[T]) -> Box<[T]> {
            let mut fresh = Vec::with_capacity(items.len());
            fresh.extend_from_slice(items);
            fresh.into_boxed_slice()
        }
        let unmodeled = &*self.unmodeled;
        ModelPlan {
            nodes: self.nodes.clone(),
            props: self.props.clone(),
            values: self.values.clone(),
            others: copy(&self.others),
            floats: self.floats.clone(),
            text: self.text.clone(),
            attributes: self.attributes.clone(),
            tags: self.tags.clone(),
            extras: self.extras.clone(),
            unmodeled: Arc::new(UnmodeledTable { entries: unmodeled.entries.clone(), values: copy(&unmodeled.values), text: unmodeled.text.clone(), floats: unmodeled.floats.clone() }),
            warnings: self.warnings.clone(),
            tagged: self.tagged.clone(),
            cross_root: self.cross_root,
            cross_member: self.cross_member,
        }
    }

    /// [`ModelPlan::compacted`] of a plan that others hold too.
    pub fn clone_compacted(plan: &ModelPlan) -> ModelPlan {
        ModelPlan {
            nodes: plan.nodes.clone(),
            props: plan.props.clone(),
            values: plan.values.clone(),
            others: plan.others.clone(),
            floats: plan.floats.clone(),
            text: plan.text.clone(),
            attributes: plan.attributes.clone(),
            tags: plan.tags.clone(),
            extras: plan.extras.clone(),
            unmodeled: Arc::new(UnmodeledTable { entries: plan.unmodeled.entries.clone(), values: plan.unmodeled.values.clone(), text: plan.unmodeled.text.clone(), floats: plan.unmodeled.floats.clone() }),
            warnings: plan.warnings.clone(),
            tagged: plan.tagged.clone(),
            cross_root: plan.cross_root,
            cross_member: plan.cross_member,
        }
    }

    /// Whether every range, index and reference of the plan is within its arrays (a plan read from
    /// a file is checked before use).
    fn consistent(&self) -> bool {
        let within = |span: Span, len: usize| span.start as usize + span.len as usize <= len;
        let count = self.nodes.len() as u32;
        let flat = |value: &FlatVariant, text: usize, floats: usize| match value {
            FlatVariant::String(span) | FlatVariant::BinaryString(span) | FlatVariant::ContentId(span) | FlatVariant::SharedString(span) | FlatVariant::Content(Some(span)) => within(*span, text),
            FlatVariant::NumberSequence(span) => within(*span, floats) && span.len % 3 == 0,
            FlatVariant::ColorSequence(span) => within(*span, floats) && span.len % 4 == 0,
            FlatVariant::Plain(_) | FlatVariant::Content(None) | FlatVariant::Other(_) => true,
        };
        let value = |raw: &RawVal| match raw.get() {
            Some(PlanVal::Text(span)) => within(span, self.text.len()),
            Some(PlanVal::Other(index)) => (index as usize) < self.others.len(),
            Some(_) => true,
            None => false,
        };
        let unmodeled = &*self.unmodeled;
        self.nodes.iter().enumerate().all(|(index, node)| {
            let index = index as u32;
            let parent_ok = match node.parent() {
                Some(parent) => parent < index && node.end <= self.nodes[parent as usize].end,
                None => true,
            };
            parent_ok
                && node.end > index
                && node.end <= count
                && within(node.name, self.text.len())
                && within(node.props, self.props.len())
                && within(node.unmodeled, unmodeled.entries.len())
                && (node.extra == NO_EXTRA || (node.extra as usize) < self.extras.len())
                && node.refs <= 1
        }) && self.props.iter().all(|prop| if prop.value & NODE_REF != 0 { prop.value & !NODE_REF < count } else { (prop.value as usize) < self.values.len() })
            && self.values.iter().all(value)
            && self.others.iter().all(|other| flat(other, self.text.len(), self.floats.len()))
            && self.attributes.iter().all(|attribute| {
                within(attribute.name, self.text.len())
                    && match attribute.kind {
                        0 => value(&attribute.value),
                        1 => attribute.target < count,
                        _ => false,
                    }
            })
            && self.tags.iter().all(|&tag| within(tag, self.text.len()))
            && self.extras.iter().all(|extra| within(extra.attributes, self.attributes.len()) && within(extra.tags, self.tags.len()) && extra.code().is_none_or(|code| within(code, self.text.len())))
            && unmodeled.entries.iter().all(|entry| {
                within(entry.name, unmodeled.text.len())
                    && match entry.value() {
                        Some(UnmodeledValue::Shared(index)) => (index as usize) < unmodeled.values.len(),
                        Some(UnmodeledValue::Id(_)) => true,
                        None => false,
                    }
            })
            && unmodeled.values.iter().all(|v| flat(v, unmodeled.text.len(), unmodeled.floats.len()))
            && self.tagged.iter().all(|&node| node < count)
    }

    /// The names of the plan's roots.
    pub fn root_names(&self) -> impl Iterator<Item = &[u8]> {
        self.roots().map(|index| self.bytes(self.nodes[index as usize].name))
    }

    /// The class of the plan's first root; None for a plan of none.
    pub fn root_class(&self) -> Option<ClassId> {
        self.roots().next().map(|index| self.nodes[index as usize].class)
    }

    /// Whether the plan's first root gives property `name`.
    pub fn root_gives(&self, name: NameId) -> bool {
        self.roots().next().is_some_and(|index| self.props[self.nodes[index as usize].props.range()].iter().any(|prop| prop.name == name))
    }

    /// A saved enum on the first root, for a service that takes only selected properties from a place.
    #[doc(hidden)]
    pub fn root_enum(&self, name: NameId) -> Option<EnumItemId> {
        let root = self.nodes.first()?;
        let prop = self.props[root.props.range()].iter().find(|prop| prop.name == name && prop.value & NODE_REF == 0)?;
        match self.val(prop.value) {
            PlanVal::EnumItem(item) => Some(item),
            _ => None,
        }
    }

    /// The instances the plan makes.
    pub fn len(&self) -> usize {
        self.nodes.len()
    }

    pub fn is_empty(&self) -> bool {
        self.nodes.is_empty()
    }

    /// Unknown classes imported as Folder (each instantiation reports them).
    pub fn warnings(&self) -> &[String] {
        &self.warnings
    }

    fn bytes(&self, span: Span) -> &[u8] {
        &self.text[span.range()]
    }

    /// The distinct tags its instances carry, in the order first met (what a bundle not imported yet holds for CollectionService:
    /// project::model_assets `import_tagged`)
    pub fn tag_names(&self) -> Vec<&[u8]> {
        let mut out: Vec<&[u8]> = Vec::new();
        for &node in self.tagged.iter() {
            let Some(extra) = self.extra(&self.nodes[node as usize]) else { continue };
            for &tag in &self.tags[extra.tags.range()] {
                let name = self.bytes(tag);
                if !out.contains(&name) {
                    out.push(name);
                }
            }
        }
        out
    }

    fn extra(&self, node: &PlanNode) -> Option<&PlanExtra> {
        (node.extra != NO_EXTRA).then(|| &self.extras[node.extra as usize])
    }

    /// Whether node `index` holds an attribute Rojo resolves Ref properties by (`Rojo_Id`, `Rojo_Target_<Property>`)
    fn holds_rojo_ref(&self, index: usize) -> bool {
        let Some(extra) = self.extra(&self.nodes[index]) else { return false };
        self.attributes[extra.attributes.range()].iter().any(|attribute| {
            let name = self.bytes(attribute.name);
            name == b"Rojo_Id" || name.starts_with(b"Rojo_Target_")
        })
    }

    /// The root nodes, in order.
    fn roots(&self) -> impl Iterator<Item = u32> + '_ {
        self.siblings_from(0, self.nodes.len() as u32)
    }

    /// The children of node `index`, in order.
    fn children(&self, index: u32) -> impl Iterator<Item = u32> + '_ {
        self.siblings_from(index + 1, self.end(index))
    }

    /// The node after node `index`'s subtree: past `index` and within the plan, so that a walk by it always ends. A plan
    /// is made and read so ([`ModelPlan::consistent`]); one that is not any more lost the memory of its mapped file
    /// (plan/store.rs), which raises an error instead of a walk without end, or children missed in silence.
    fn end(&self, index: u32) -> u32 {
        let end = self.nodes[index as usize].end;
        if end <= index || end as usize > self.nodes.len() {
            self.broken(index, end);
        }
        end
    }

    #[cold]
    #[inline(never)]
    fn broken(&self, index: u32, end: u32) -> ! {
        panic!("a converted model changed in memory: instance {index} of {} ends at {end} (was its .plan file replaced while in use?)", self.nodes.len())
    }

    /// The bytes its arrays hold (a mapped plan's are its file's pages), which is nearly all of it
    #[doc(hidden)]
    pub fn held_bytes(&self) -> usize {
        fn of<T>(items: &[T]) -> usize {
            std::mem::size_of_val(items)
        }
        let unmodeled = &*self.unmodeled;
        of(&self.nodes)
            + of(&self.props)
            + of(&self.values)
            + of(&self.others)
            + of(&self.floats)
            + of(&self.text)
            + of(&self.attributes)
            + of(&self.tags)
            + of(&self.extras)
            + of(&self.tagged)
            + of(&unmodeled.entries)
            + of(&unmodeled.text)
            + of(&unmodeled.floats)
            + of(&unmodeled.values)
    }

    /// Whether every node ends as [`ModelPlan::end`] needs it: an import looks before it makes anything, and has the
    /// model converted again when not.
    #[doc(hidden)]
    pub fn whole(&self) -> bool {
        let count = self.nodes.len() as u32;
        self.nodes.iter().enumerate().all(|(index, node)| node.end > index as u32 && node.end <= count)
    }

    /// The nodes from `first` on, each after the previous one's subtree, before `end`.
    fn siblings_from(&self, first: u32, end: u32) -> impl Iterator<Item = u32> + '_ {
        let mut next = first;
        std::iter::from_fn(move || {
            if next >= end {
                return None;
            }
            let current = next;
            next = self.end(current);
            Some(current)
        })
    }

    /// The nodes node `index` references (by property or attribute).
    fn references(&self, index: u32) -> impl Iterator<Item = u32> + '_ {
        let node = &self.nodes[index as usize];
        let props = self.props[node.props.range()].iter().filter(|prop| prop.value & NODE_REF != 0).map(|prop| prop.value & !NODE_REF);
        let attributes = self.extra(node).map_or(&[][..], |extra| &self.attributes[extra.attributes.range()]).iter().filter_map(|attribute| match attribute.get() {
            Some(PlanAttribute::Instance(target)) => Some(target),
            _ => None,
        });
        props.chain(attributes)
    }

    /// Makes the plan's instances in `engine` (the roots children of `parent` when given), as
    /// ConvertLune makes them; returns the roots.
    /// Instantiates the plan with shared [`PlanProps`] so unchanged nodes without instance references
    /// read properties and attributes through the memory-mapped plan instead of owned vectors.
    #[doc(hidden)]
    pub fn instantiate_shared(self: &Arc<Self>, engine: &Engine, parent: Option<InstanceId>) -> Vec<InstanceId> {
        self.instantiate_with_table(engine, parent, Some(Rc::new(PlanProps::new_with(self.clone(), engine.reflection.clone()))))
    }

    pub fn instantiate(&self, engine: &Engine, parent: Option<InstanceId>) -> Vec<InstanceId> {
        self.instantiate_with_table(engine, parent, None)
    }

    fn instantiate_with_table(&self, engine: &Engine, parent: Option<InstanceId>, table: Option<Rc<PlanProps>>) -> Vec<InstanceId> {
        let reflection = &engine.reflection;
        let mut texts = Texts::default();
        let mut ids: Vec<InstanceId> = Vec::with_capacity(self.nodes.len());
        let mut result = Vec::new();
        {
            let mut state = engine.state.borrow_mut();
            for node in self.nodes.iter() {
                let name = texts.get(self, node.name);
                let id = core::create_named_str(&mut state, reflection, node.class, name);
                match node.parent() {
                    Some(index) => state.dom.attach(id, ids[index as usize]),
                    None => {
                        if let Some(parent) = parent {
                            state.dom.attach(id, parent);
                        }
                        result.push(id);
                    }
                }
                ids.push(id);
            }
        }
        for warning in &self.warnings {
            engine.warn(warning.clone());
        }
        let mut state = engine.state.borrow_mut();
        for (index, &id) in ids.iter().enumerate() {
            fill(&mut state, reflection, self, index as u32, id, &mut texts, table.as_ref(), |target| ids[target as usize]);
        }
        // (the instances holding Rojo's Ref attributes, which a project's mount resolves: project::resolve_rojo_refs)
        for (index, &id) in ids.iter().enumerate() {
            if self.holds_rojo_ref(index) {
                crate::project::note_rojo_ref(&mut state, id);
            }
        }
        index_made_in_worlds(&mut state, reflection, &ids);
        result
    }

    /// Instantiates only the children (and descendants) of the plan's single root directly under
    /// `parent` using shared [`PlanProps`].
    #[doc(hidden)]
    pub fn instantiate_root_children_shared(self: &Arc<Self>, engine: &Engine, parent: InstanceId) -> Vec<InstanceId> {
        self.instantiate_root_children_with_table(engine, parent, Some(Rc::new(PlanProps::new_with(self.clone(), engine.reflection.clone()))), false)
    }

    /// Instantiates only the children (and descendants) of the plan's single root directly under
    /// `parent`, skipping node 0 itself. Any property reference targeting node 0 resolves to `Nil`,
    /// matching converting `source.children()` into an existing service root.
    #[doc(hidden)]
    pub fn instantiate_root_children(&self, engine: &Engine, parent: InstanceId) -> Vec<InstanceId> {
        self.instantiate_root_children_with_table(engine, parent, None, false)
    }

    /// Put a decoded sequence into the instance that a second caller already received.
    /// Keep the caller's name, parent, attributes and tags, and resolve references to it.
    #[doc(hidden)]
    pub fn fill_bare_root(&self, engine: &Engine, root: InstanceId) -> Vec<InstanceId> {
        if self.root_count() == 1 && engine.state.borrow().dom.get(root).is_some_and(|instance| {
            instance.class == self.nodes[0].class && !instance.has(flags::DESTROYED)
        }) {
            self.instantiate_root_children_with_table(engine, root, None, true)
        } else {
            Vec::new()
        }
    }

    fn instantiate_root_children_with_table(&self, engine: &Engine, parent: InstanceId, table: Option<Rc<PlanProps>>, fill_root: bool) -> Vec<InstanceId> {
        if !fill_root && self.nodes.len() <= 1 {
            return Vec::new();
        }
        let reflection = &engine.reflection;
        let mut texts = Texts::default();
        let mut ids: Vec<InstanceId> = Vec::with_capacity(self.nodes.len());
        ids.push(if fill_root { parent } else { UNMADE });
        let mut result = Vec::new();
        {
            let mut state = engine.state.borrow_mut();
            for node in self.nodes.iter().skip(1) {
                let name = texts.get(self, node.name);
                let id = core::create_named_str(&mut state, reflection, node.class, name);
                match node.parent() {
                    Some(0) | None => {
                        state.dom.attach(id, parent);
                        result.push(id);
                    }
                    Some(index) => state.dom.attach(id, ids[index as usize]),
                }
                ids.push(id);
            }
        }
        for warning in &self.warnings {
            engine.warn(warning.clone());
        }
        let mut state = engine.state.borrow_mut();
        if fill_root {
            let node = &self.nodes[0];
            let root = state.dom.at_mut(parent);
            for &Prop { name, value } in &self.props[node.props.range()] {
                if name != K::Name as NameId && name != K::Parent as NameId {
                    let value = if value & NODE_REF == 0 { self.value(reflection, &mut texts, value) } else { made_or_nil(ids[(value & !NODE_REF) as usize]) };
                    root.store(name, value);
                }
            }
            if node.refs != 0 { root.flags |= flags::HOLDS_REFS; }
            if node.unmodeled.len > 0 {
                root.cold_mut().unmodeled = Some(Unmodeled { table: self.unmodeled.clone(), span: node.unmodeled });
            }
        }
        for (index, &id) in ids.iter().enumerate().skip(1) {
            fill(&mut state, reflection, self, index as u32, id, &mut texts, table.as_ref(), |target| ids[target as usize]);
        }
        for (index, &id) in ids.iter().enumerate().skip(1) {
            if self.holds_rojo_ref(index) {
                crate::project::note_rojo_ref(&mut state, id);
            }
        }
        index_made_in_worlds(&mut state, reflection, &ids[1..]);
        result
    }

    /// Makes a place file's instances in an engine that has some of them already ([`crate::project::load_place`]): root `k` is
    /// `roots[k]` when given (the service of its class, which keeps its class, name and identity and takes the root's values as
    /// [`ModelPlan::merge_root_into`] gives them; with none, the root and what is below it are made in no parent), and below an
    /// instance that was there, a node of the name and class of a child the engine made already (the Workspace's Camera and
    /// Terrain, StarterPlayer's script folders, TextChatService's configurations) is that child, which takes the node's values the
    /// same way; each child stands for one node. The rest are made as [`ModelPlan::instantiate`] makes them, below the instance of
    /// their node's parent, every reference across the plan resolved. Returns how many instances were made.
    pub fn instantiate_over(&self, engine: &Engine, roots: &[Option<InstanceId>]) -> usize {
        let reflection = &engine.reflection;
        let mut texts = Texts::default();
        let mut ids: Vec<InstanceId> = Vec::with_capacity(self.nodes.len());
        let mut there = vec![false; self.nodes.len()];
        let mut taken: rustc_hash::FxHashSet<InstanceId> = Default::default();
        let mut made = 0;
        let mut root = 0;
        {
            let mut state = engine.state.borrow_mut();
            for (index, node) in self.nodes.iter().enumerate() {
                let found = match node.parent() {
                    None => {
                        root += 1;
                        roots.get(root - 1).copied().flatten()
                    }
                    Some(parent) if there[parent as usize] => {
                        let name = self.bytes(node.name);
                        state.dom.children_of(ids[parent as usize]).iter().copied().find(|&child| {
                            let instance = state.dom.at(child);
                            instance.class == node.class && instance.name.as_bytes() == name && !taken.contains(&child)
                        })
                    }
                    Some(_) => None,
                };
                let id = match found {
                    Some(id) => {
                        there[index] = true;
                        taken.insert(id);
                        id
                    }
                    None => {
                        let name = texts.get(self, node.name);
                        let id = core::create_named_str(&mut state, reflection, node.class, name);
                        if let Some(parent) = node.parent() {
                            state.dom.attach(id, ids[parent as usize]);
                        }
                        made += 1;
                        id
                    }
                };
                ids.push(id);
            }
        }
        for warning in &self.warnings {
            engine.warn(warning.clone());
        }
        let mut state = engine.state.borrow_mut();
        let resolve = |target: u32| ids[target as usize];
        for (index, &id) in ids.iter().enumerate() {
            if there[index] {
                // (a place file gives an instance its Attributes and Tags as properties: they replace the engine's)
                self.merge_node_into(&mut state, reflection, &mut texts, index as u32, id, Given { attributes: true, tags: true }, Some(&resolve));
            } else {
                fill(&mut state, reflection, self, index as u32, id, &mut texts, None, resolve);
                if self.holds_rojo_ref(index) {
                    crate::project::note_rojo_ref(&mut state, id);
                }
            }
        }
        made
    }

    /// Gives `target` the values of the plan's one root: its properties over the target's (one the root lacks is kept), its
    /// attributes and tags when it has any, its Source in memory, and the values the engine doesn't model over the target's.
    /// The target keeps its class, name, children and identity, and no event fires: what a Rojo meta file or project node sets
    /// on the instance its file, directory or `$path` made (project.rs merge_values). `given`: the root was given its Attributes
    /// and its Tags as properties, which then replace the target's even when they hold none (`"Tags": []`, as `rojo build` writes it).
    pub fn merge_root_into(&self, state: &mut State, reflection: &Reflection, target: InstanceId, given: Given) {
        debug_assert_eq!(self.root_count(), 1);
        let mut texts = Texts::default();
        self.merge_node_into(state, reflection, &mut texts, 0, target, given, None);
    }

    /// [`ModelPlan::merge_root_into`] of node `index`; `resolve` gives the instance standing for a node the node references
    /// (without it, its references are left out, as a meta file's plan has none to give).
    #[allow(clippy::too_many_arguments)]
    fn merge_node_into(&self, state: &mut State, reflection: &Reflection, texts: &mut Texts, index: u32, target: InstanceId, given: Given, resolve: Option<&dyn Fn(u32) -> InstanceId>) {
        if self.holds_rojo_ref(index as usize) {
            crate::project::note_rojo_ref(state, target);
        }
        let node = &self.nodes[index as usize];
        let extra = self.extra(node).copied().unwrap_or_default();
        let values: Vec<(NameId, Value)> = self.props[node.props.range()]
            .iter()
            .filter(|prop| (prop.value & NODE_REF == 0 || resolve.is_some()) && prop.name != K::Name as NameId)
            .map(|prop| match resolve {
                Some(resolve) if prop.value & NODE_REF != 0 => (prop.name, made_or_nil(resolve(prop.value & !NODE_REF))),
                _ => (prop.name, self.value(reflection, texts, prop.value)),
            })
            .collect();
        let class = state.dom.at(target).class;
        for (name, value) in values {
            // (a file's Lighting.ClockTime sets the time of day, which TimeOfDay holds: services/clock.rs)
            let (name, value) = crate::services::clock::mounted(reflection, class, name, value);
            core::raw_set_silent(state, reflection, target, name, value);
        }
        // (the file `rojo build` writes holds the merged values)
        crate::derived::copied_file_mesh(state, reflection, target, &[K::TextureId]);
        let attributes: Vec<(Str, Value)> = self.attributes[extra.attributes.range()]
            .iter()
            .filter_map(|attribute| match attribute.get() {
                Some(PlanAttribute::Value(value)) => Some((texts.get(self, attribute.name), plan_value(self, reflection, texts, &value))),
                _ => None,
            })
            .collect();
        if !attributes.is_empty() || given.attributes {
            state.dom.at_mut(target).cold_mut().attributes = attributes.into();
        }
        let tags: Vec<Str> = self.tags[extra.tags.range()].iter().map(|&tag| texts.get(self, tag)).collect();
        if !tags.is_empty() || given.tags {
            for tag in &tags {
                services::note_tag(state, target, tag);
            }
            state.dom.at_mut(target).cold_mut().tags = tags.into();
        }
        if let Some(code) = extra.code() {
            state.dom.at_mut(target).set_source(Some(Rc::from(self.bytes(code))));
        }
        // (what the engine doesn't model goes with the target too, as a made node's does: the recorder writes it, Lighting's
        // Technology; one of a name it held already is replaced)
        if node.unmodeled.len > 0 {
            let given = Unmodeled { table: self.unmodeled.clone(), span: node.unmodeled };
            crate::meshes_collision::loaded(state, target, &given);
            let merged = match &state.dom.at(target).cold().unmodeled {
                Some(held) => {
                    let mut entries: Vec<(String, Variant)> = held.iter().filter(|(name, _)| !given.iter().any(|(own, _)| own == *name)).map(|(name, value)| (name.to_string(), value)).collect();
                    entries.extend(given.iter().map(|(name, value)| (name.to_string(), value)));
                    Unmodeled::of(&entries)
                }
                None => given,
            };
            state.dom.at_mut(target).cold_mut().unmodeled = Some(merged);
        }
    }

    /// How many roots the plan has (a manifest bundle as uploaded has one: the instance the game
    /// installs at its path).
    pub fn root_count(&self) -> usize {
        self.roots().count()
    }

    /// The names of the children of the plan's first root (what [`ModelPlan::instantiate_lazy_as`]
    /// and [`ModelPlan::instantiate_lazy_members`] make under the instance they are given).
    pub fn first_root_child_names(&self) -> impl Iterator<Item = &[u8]> {
        let children = if self.nodes.is_empty() { 1..1 } else { 1..self.end(0) };
        self.siblings_from(children.start, children.end).map(|index| self.bytes(self.nodes[index as usize].name))
    }

    /// Makes the plan's roots as children of `parent` and the rest of its instances as they are
    /// looked at ([`materialize_lazy`]: before a script lists or finds the children of one, moves it
    /// or calls one of its methods), with the serials, build work and joints that making them all
    /// now would note. The instances a made instance references are made with it, the tagged
    /// ones at once, and those below an instance made in a world with it (make_level). Returns the roots.
    pub fn instantiate_lazy(self: &Arc<Self>, state: &mut State, reflection: &Reflection, parent: InstanceId) -> Vec<InstanceId> {
        self.import_lazy(state, reflection, Placing::Roots(parent))
    }

    /// [`ModelPlan::instantiate_lazy`] of a plan of one root that `target` stands for (a manifest
    /// bundle's placeholder at the bundle's path, which a script may hold already): `target` becomes
    /// the root, taking its class, properties, attributes and tags and keeping its own name, children
    /// and identity, and the root's children are made after its own. The plan must have one root.
    pub fn instantiate_lazy_as(self: &Arc<Self>, state: &mut State, reflection: &Reflection, target: InstanceId) {
        debug_assert_eq!(self.root_count(), 1);
        self.import_lazy(state, reflection, Placing::As(target));
    }

    /// [`ModelPlan::instantiate_lazy_as`] of a destroyed `target` a script still holds: it takes the root's class, values,
    /// attributes and tags, and nothing below the root is made (the game's instance lost its children when it was destroyed;
    /// a value referencing one of them reads nil). No event fires. The plan must have one root.
    pub fn instantiate_root(self: &Arc<Self>, state: &mut State, reflection: &Reflection, target: InstanceId) {
        debug_assert_eq!(self.root_count(), 1);
        let import = state.project.imports.len() as u32;
        state.project.imports.push(LazyImport { plan: self.clone(), ids: vec![UNMADE; self.nodes.len()], serial_base: 0, texts: Texts::default(), props: Rc::new(PlanProps::new(self.clone())) });
        let node = &self.nodes[0];
        state.dom.set_class(reflection, target, node.class);
        let instance = state.dom.at_mut(target);
        instance.flags &= !(flags::STUDIO_ONLY | flags::BUNDLE_ROOT);
        instance.flags |= flags::MATERIALIZED;
        instance.set_studio_node(crate::dom::StudioNode::None);
        state.project.imports[import as usize].ids[0] = target;
        let ids = std::mem::take(&mut state.project.imports[import as usize].ids);
        let mut texts = std::mem::take(&mut state.project.imports[import as usize].texts);
        let table = state.project.imports[import as usize].props.clone();
        fill(state, reflection, self, 0, target, &mut texts, Some(&table), |referenced| ids[referenced as usize]);
        let import_state = &mut state.project.imports[import as usize];
        import_state.ids = ids;
        import_state.texts = texts;
    }

    /// [`ModelPlan::instantiate_lazy`] of the children of a plan's one root as children of `parent`
    /// (a loose manifest bundle: the game moves its instance's members into the parent folder and
    /// drops the instance, so the root itself is never made and references to it read nil). Returns
    /// the members.
    pub fn instantiate_lazy_members(self: &Arc<Self>, state: &mut State, reflection: &Reflection, parent: InstanceId) -> Vec<InstanceId> {
        debug_assert_eq!(self.root_count(), 1);
        self.import_lazy(state, reflection, Placing::Members(parent))
    }

    fn import_lazy(self: &Arc<Self>, state: &mut State, reflection: &Reflection, placing: Placing) -> Vec<InstanceId> {
        let count = self.nodes.len() as u32;
        let serial_base = state.dom.reserve_serials(count);
        state.sched.note_build_work_many(count);
        for node in self.nodes.iter() {
            state.joints.note_created(node.class);
        }
        let import = state.project.imports.len() as u32;
        state.project.imports.push(LazyImport { plan: self.clone(), ids: vec![UNMADE; self.nodes.len()], serial_base, texts: Texts::default(), props: Rc::new(PlanProps::new(self.clone())) });
        // (and whether references across what it makes at once make everything now)
        let (made, above, eager): (Vec<u32>, InstanceId, bool) = match placing {
            Placing::Roots(parent) => {
                let roots: Vec<u32> = self.roots().collect();
                make_level(state, reflection, import, parent, &roots);
                (roots, parent, self.cross_root)
            }
            Placing::As(target) => {
                // (a folder's children are made at once, each its own region as a folder bundle's
                // roots were; any other root is one region, made whole before it or anything in it moves)
                let region = make_as(state, reflection, import, 0, target);
                (vec![0], target, !region && self.cross_member)
            }
            Placing::Members(parent) => {
                let members: Vec<u32> = self.roots().next().map(|root| self.children(root).collect()).unwrap_or_default();
                make_level(state, reflection, import, parent, &members);
                (members, parent, self.cross_member)
            }
        };
        for &node in self.tagged.iter() {
            ensure_made(state, reflection, import, node);
        }
        if eager {
            let ids = state.project.imports[import as usize].ids.clone();
            for &node in &made {
                materialize_lazy_subtree(state, reflection, ids[node as usize]);
            }
        }
        // the folders above hold lazily made instances: moving one makes them first
        let mut current = Some(above);
        while let Some(node) = current {
            let instance = state.dom.at_mut(node);
            if instance.has(flags::LAZY_ABOVE) {
                break;
            }
            instance.set_flag(flags::LAZY_ABOVE, true);
            current = instance.parent;
        }
        let ids = &state.project.imports[import as usize].ids;
        made.iter().map(|&node| ids[node as usize]).collect()
    }

    /// Value `index` of the plan (a checked plan holds only values there are).
    fn val(&self, index: u32) -> PlanVal {
        self.values[index as usize].get().unwrap_or(PlanVal::Nil)
    }

    /// Value `index` of the plan as an engine value: made once per instantiation, then shared by the
    /// instances that hold it (values are immutable: shared datatype values read as their own copies).
    fn value(&self, reflection: &Reflection, texts: &mut Texts, index: u32) -> Value {
        if let Some(Some(made)) = texts.values.get(index as usize) {
            return made.clone();
        }
        let made = plan_value(self, reflection, texts, &self.val(index));
        if texts.values.len() < self.values.len() {
            texts.values.resize(self.values.len(), None);
        }
        texts.values[index as usize] = Some(made.clone());
        made
    }
}

/// A plan value as an engine value (strings made once per instantiation).
fn plan_value(plan: &ModelPlan, reflection: &Reflection, texts: &mut Texts, value: &PlanVal) -> Value {
    match value {
        PlanVal::Nil => Value::Nil,
        PlanVal::Bool(b) => Value::Bool(*b),
        PlanVal::Number(n) => Value::Number(*n),
        PlanVal::EnumItem(item) => Value::EnumItem(*item),
        PlanVal::UDim(u) => Value::UDim(*u),
        PlanVal::UDim2(u) => Value::UDim2(*u),
        PlanVal::Vector2(v) => Value::Vector2(*v),
        PlanVal::Vector3(v) => Value::Vector3(*v),
        PlanVal::Color3(c) => Value::Color3(*c),
        PlanVal::Rect(r) => Value::Rect(*r),
        PlanVal::NumberRange(r) => Value::NumberRange(*r),
        PlanVal::Text(span) => Value::String(texts.get(plan, *span)),
        PlanVal::CFrame(c) => Value::Dom(Rc::new(Variant::CFrame(*c))),
        // (from_dom made a value of it when the plan was converted)
        PlanVal::Other(index) => match &plan.others[*index as usize] {
            // (what value::from_dom makes of these, without the rbx-dom value)
            FlatVariant::Content(None) => Value::Content(Rc::new(value::ContentValue::None)),
            FlatVariant::Content(Some(span)) if span.len > 0 => Value::Content(Rc::new(value::ContentValue::Uri(texts.get(plan, *span)))),
            FlatVariant::Content(Some(_)) => Value::Content(Rc::new(value::ContentValue::None)),
            FlatVariant::Plain(variant) => value::from_dom(reflection, variant).unwrap_or(Value::Nil),
            other => value::from_dom(reflection, &other.variant(&plan.text, &plan.floats)).unwrap_or(Value::Nil),
        },
    }
}

/// The property values of a lazily imported plan's made nodes as engine values, made once per import,
/// and the Name each made node stores: the properties of an instance made of a node without instance
/// references, and of its unchanged copies, are read through it ([`Props::Plan`]) until written. Its
/// nodes' attributes too ([`crate::dom::Attributes::Plan`]), made when first read.
pub struct PlanProps {
    plan: Arc<ModelPlan>,
    /// The plan's distinct values, each made when a node holding it is made
    values: Box<[std::cell::OnceCell<Value>]>,
    /// The Name stored on each made node
    names: Box<[std::cell::OnceCell<Value>]>,
    /// The attributes of each node with extras (by its extra), made when first read
    attributes: Box<[std::cell::OnceCell<Box<[(Str, Value)]>>]>,
    /// What makes them: the reflection and the strings made so far
    reflection: Option<Arc<Reflection>>,
    texts: std::cell::RefCell<Texts>,
}

impl PlanProps {
    fn new(plan: Arc<ModelPlan>) -> PlanProps {
        let values = (0..plan.values.len()).map(|_| std::cell::OnceCell::new()).collect();
        let names = (0..plan.nodes.len()).map(|_| std::cell::OnceCell::new()).collect();
        let attributes = (0..plan.extras.len()).map(|_| std::cell::OnceCell::new()).collect();
        PlanProps { plan, values, names, attributes, reflection: Reflection::shared().ok(), texts: Default::default() }
    }

    fn new_with(plan: Arc<ModelPlan>, reflection: Arc<Reflection>) -> PlanProps {
        let values = (0..plan.values.len()).map(|_| std::cell::OnceCell::new()).collect();
        let names = (0..plan.nodes.len()).map(|_| std::cell::OnceCell::new()).collect();
        let attributes = (0..plan.extras.len()).map(|_| std::cell::OnceCell::new()).collect();
        PlanProps { plan, values, names, attributes, reflection: Some(reflection), texts: Default::default() }
    }

    /// What a loopback batch carries of the table (loopback/sendable.rs): its plan and reflection, which another thread can own
    pub(crate) fn sent(&self) -> (Arc<ModelPlan>, Option<Arc<Reflection>>) {
        (self.plan.clone(), self.reflection.clone())
    }

    /// What a loopback batch carries of a node read through the table besides the table itself ([`PlanProps::sent`]): the Name its
    /// instance stores, which the table holds only once that instance was made ([`fill`])
    pub(crate) fn sent_name(&self, node: u32) -> Option<Value> {
        self.names[node as usize].get().cloned()
    }

    /// A table made again of [`PlanProps::sent`] takes node `node` of a batch as the sender's table had it once its instance was
    /// made ([`fill`]): the Name sent with it, and its values, made now. Without them, a read through the table finds neither.
    pub(crate) fn take_sent(&self, node: u32, name: Option<Value>) {
        if let Some(name) = name {
            let _ = self.names[node as usize].set(name);
        }
        let Some(reflection) = self.reflection.as_deref() else { return };
        let mut texts = self.texts.borrow_mut();
        for prop in &self.plan.props[self.plan.nodes[node as usize].props.range()] {
            self.value(reflection, &mut texts, prop.value);
        }
    }

    /// A table made again of [`PlanProps::sent`]: the same plan and reflection, its values made when read, as any table's
    pub(crate) fn of_sent(plan: Arc<ModelPlan>, reflection: Option<Arc<Reflection>>) -> PlanProps {
        let values = (0..plan.values.len()).map(|_| std::cell::OnceCell::new()).collect();
        let names = (0..plan.nodes.len()).map(|_| std::cell::OnceCell::new()).collect();
        let attributes = (0..plan.extras.len()).map(|_| std::cell::OnceCell::new()).collect();
        PlanProps { plan, values, names, attributes, reflection, texts: Default::default() }
    }

    /// Node `node`'s attributes, made now when they were not (a node read through it has some and
    /// none references an instance: [`fill`]).
    pub(crate) fn attributes(&self, node: u32) -> &[(Str, Value)] {
        let extra = self.plan.nodes[node as usize].extra;
        if extra == NO_EXTRA {
            return &[];
        }
        self.attributes[extra as usize].get_or_init(|| {
            let (plan, Some(reflection)) = (&self.plan, self.reflection.as_deref()) else { return Box::new([]) };
            let mut texts = self.texts.borrow_mut();
            plan.attributes[plan.extras[extra as usize].attributes.range()]
                .iter()
                .map(|attribute| {
                    let value = match attribute.get() {
                        Some(PlanAttribute::Value(value)) => plan_value(plan, reflection, &mut texts, &value),
                        _ => Value::Nil,
                    };
                    (texts.get(plan, attribute.name), value)
                })
                .collect()
        })
    }

    /// How many attributes node `node` has.
    pub(crate) fn attribute_count(&self, node: u32) -> usize {
        let extra = self.plan.nodes[node as usize].extra;
        if extra == NO_EXTRA { 0 } else { self.plan.extras[extra as usize].attributes.len as usize }
    }

    /// Whether every attribute of `node` is guaranteed unchanged by `loopback::wire::portable_attribute`
    /// (no instance references and no `CFrame`/`Other` variants), checked on packed metadata without
    /// forcing `OnceCell` materialization.
    #[doc(hidden)]
    pub fn attributes_portable_unchanged(&self, node: u32) -> bool {
        let extra = self.plan.nodes[node as usize].extra;
        if extra == NO_EXTRA {
            return true;
        }
        self.plan.attributes[self.plan.extras[extra as usize].attributes.range()]
            .iter()
            .all(|attr| attr.kind == 0 && attr.value.kind != 12 && attr.value.kind != 13)
    }

    /// Node `node`'s stored value of property `name`.
    #[inline]
    pub(crate) fn get(&self, node: u32, name: NameId) -> Option<&Value> {
        if name == K::Name as NameId {
            return self.names[node as usize].get();
        }
        let pairs = &self.plan.props[self.plan.nodes[node as usize].props.range()];
        let index = pairs.binary_search_by_key(&name, |prop| prop.name).ok()?;
        self.values[pairs[index].value as usize].get()
    }

    /// Node `node`'s stored (name, value) pairs, sorted by name.
    #[doc(hidden)]
    pub fn iter(&self, node: u32) -> PlanPropsIter<'_> {
        PlanPropsIter { table: self, pairs: &self.plan.props[self.plan.nodes[node as usize].props.range()], name: self.names[node as usize].get() }
    }

    /// Value `index` of the plan as an engine value, made once.
    fn value(&self, reflection: &Reflection, texts: &mut Texts, index: u32) -> &Value {
        self.values[index as usize].get_or_init(|| plan_value(&self.plan, reflection, texts, &self.plan.val(index)))
    }
}

/// [`PlanProps::iter`]: the plan node's pairs with the stored Name merged in.
pub struct PlanPropsIter<'a> {
    table: &'a PlanProps,
    pairs: &'a [Prop],
    name: Option<&'a Value>,
}

impl<'a> Iterator for PlanPropsIter<'a> {
    type Item = (NameId, &'a Value);

    #[inline]
    fn next(&mut self) -> Option<Self::Item> {
        const NAME: NameId = K::Name as NameId;
        if let Some(name) = self.name {
            if self.pairs.first().is_none_or(|prop| prop.name > NAME) {
                self.name = None;
                return Some((NAME, name));
            }
        }
        let (prop, rest) = self.pairs.split_first()?;
        self.pairs = rest;
        Some((prop.name, self.table.values[prop.value as usize].get().expect("a node's values are made with it")))
    }
}

/// Stores a made plan node's properties, attributes, tags, source and unmodeled values on `id`
/// (`resolve` gives the instance made for a node it references). With `table` (a lazy import's), a node
/// without instance references whose instance stores only its Name reads its properties through it.
#[allow(clippy::too_many_arguments)]
fn fill(state: &mut State, reflection: &Reflection, plan: &ModelPlan, index: u32, id: InstanceId, texts: &mut Texts, table: Option<&Rc<PlanProps>>, resolve: impl Fn(u32) -> InstanceId) {
    let node = &plan.nodes[index as usize];
    let extra = plan.extra(node).copied().unwrap_or_default();
    let tags: Vec<Str> = plan.tags[extra.tags.range()].iter().map(|&tag| texts.get(plan, tag)).collect();
    for tag in &tags {
        services::note_tag(state, id, tag);
    }
    let own = &plan.props[node.props.range()];
    let instance = state.dom.at_mut(id);
    let only_name = matches!(instance.props(), Props::Own(stored) if stored.len() == 1 && stored[0].0 == K::Name as NameId);
    match table {
        Some(table) if node.refs == 0 && only_name && table.names[index as usize].get().is_none() && own.iter().all(|prop| prop.name != K::Name as NameId) => {
            if let Props::Own(stored) = std::mem::take(instance.props_mut()) {
                let _ = table.names[index as usize].set(stored.into_iter().next().map(|(_, name)| name).unwrap_or_default());
            }
            for prop in own {
                table.value(reflection, texts, prop.value);
            }
            instance.set_props(Props::Plan(table.clone(), index));
        }
        _ => {
            // (what storing them one by one makes: the stored Name merged in)
            let stored = std::mem::take(instance.props_mut().own_mut());
            let mut props = Vec::with_capacity(stored.len() + own.len());
            let mut stored = stored.into_iter().peekable();
            for &Prop { name, value } in own {
                while let Some(earlier) = stored.next_if(|(other, _)| *other < name) {
                    props.push(earlier);
                }
                stored.next_if(|(other, _)| *other == name);
                let value = if value & NODE_REF != 0 {
                    made_or_nil(resolve(value & !NODE_REF))
                } else {
                    match table {
                        Some(table) => table.value(reflection, texts, value).clone(),
                        None => plan.value(reflection, texts, value),
                    }
                };
                props.push((name, value));
            }
            props.extend(stored);
            instance.set_props(Props::Own(props));
        }
    }
    if node.refs != 0 {
        instance.flags |= flags::HOLDS_REFS;
    }
    let attributes = &plan.attributes[extra.attributes.range()];
    match table {
        // (read through the import, made when first read: the values a node holds are made of its plan alone)
        Some(table) if !attributes.is_empty() && table.reflection.is_some() && attributes.iter().all(|attribute| attribute.kind == 0) => {
            instance.cold_mut().attributes = crate::dom::Attributes::Plan(table.clone(), index);
        }
        _ => {
            let attributes = attributes
                .iter()
                .map(|attribute| {
                    let value = match attribute.get() {
                        Some(PlanAttribute::Value(value)) => plan_value(plan, reflection, texts, &value),
                        Some(PlanAttribute::Instance(target)) => made_or_nil(resolve(target)),
                        None => Value::Nil,
                    };
                    (texts.get(plan, attribute.name), value)
                })
                .collect::<Vec<_>>()
                .into();
            instance.set_attributes(attributes);
        }
    }
    instance.set_tags(tags.into());
    if let Some(code) = extra.code() {
        instance.set_source(Some(Rc::from(plan.bytes(code))));
    }
    if node.unmodeled.len > 0 {
        instance.cold_mut().unmodeled = Some(Unmodeled { table: plan.unmodeled.clone(), span: node.unmodeled });
    }
}

/// A plan imported lazily ([`ModelPlan::instantiate_lazy`]) and the instances made of it so far.
pub struct LazyImport {
    plan: Arc<ModelPlan>,
    /// The instance made for each node ([`UNMADE`] while it is not)
    ids: Vec<InstanceId>,
    /// Node 0's serial (each node has the serial making them all at once would have given it)
    serial_base: u32,
    texts: Texts,
    /// The values its made instances read their properties through
    props: Rc<PlanProps>,
}

impl LazyImport {
    /// The instances the import holds, made or not.
    pub fn len(&self) -> usize {
        self.ids.len()
    }

    pub fn is_empty(&self) -> bool {
        self.ids.is_empty()
    }
}

/// Indexes each joint of `made`, instances an eager instantiation made and filled, that stands in a world or JointsService
/// (world/joints.rs made_in_place), as a lazy import indexes what it makes ([`make_level`]): no Parent write took it there, so a
/// joint made after the joint index first looked at the place would link nothing (a model file mounted into the Workspace after a
/// script's PivotTo). One made outside every world is indexed by the Parent write that takes it into one.
fn index_made_in_worlds(state: &mut State, reflection: &Reflection, made: &[InstanceId]) {
    for &id in made {
        if state.dom.home(id).is_some() {
            crate::world::joints::made_in_place(state, reflection, id);
        }
    }
}

/// Makes plan nodes `nodes` of import `import` (siblings, in order) as children of `parent`:
/// first the instances, then their values (making the instances they reference).
fn make_level(state: &mut State, reflection: &Reflection, import: u32, parent: InstanceId, nodes: &[u32]) {
    let (plan, serial_base) = {
        let import = &state.project.imports[import as usize];
        (import.plan.clone(), import.serial_base)
    };
    let mut texts = std::mem::take(&mut state.project.imports[import as usize].texts);
    for &index in nodes {
        let node = &plan.nodes[index as usize];
        let id = state.dom.create_with_serial(reflection, node.class, serial_base + index);
        core::raw_set_silent(state, reflection, id, K::Name as NameId, Value::String(texts.get(&plan, node.name)));
        let pending = plan.end(index) > index + 1;
        let instance = state.dom.at_mut(id);
        instance.flags |= flags::MATERIALIZED | flags::LAZY_REGION | if pending { flags::LAZY_PENDING } else { 0 };
        state.dom.attach(id, parent);
        state.project.imports[import as usize].ids[index as usize] = id;
        if pending {
            state.project.lazy.insert(id, (import, index));
            state.project.lazy_registered = state.project.lazy_registered.wrapping_add(1);
        }
        state.project.lazy_made += 1;
    }
    state.project.imports[import as usize].texts = texts;
    for &index in nodes {
        let targets: Vec<u32> = plan.references(index).collect();
        for target in targets {
            ensure_made(state, reflection, import, target);
        }
        let id = state.project.imports[import as usize].ids[index as usize];
        let ids = std::mem::take(&mut state.project.imports[import as usize].ids);
        let mut texts = std::mem::take(&mut state.project.imports[import as usize].texts);
        let table = state.project.imports[import as usize].props.clone();
        fill(state, reflection, &plan, index, id, &mut texts, Some(&table), |target| ids[target as usize]);
        let import_state = &mut state.project.imports[import as usize];
        import_state.ids = ids;
        import_state.texts = texts;
        // (a joint made after the joint index first looked at the place is indexed now, as that look indexed the others)
        crate::world::joints::made_in_place(state, reflection, id);
    }
    // made in a world (or JointsService): everything below them is made now, as the world's walks read it whole and make nothing
    // they pass over (an assembly's joints and parts, the queries, the recorder), so a part a script reaches there moves and reads its
    // assembly as the same model made with the place does
    let made = |state: &State, index: u32| state.project.imports[import as usize].ids[index as usize];
    if !state.project.making_whole && nodes.first().is_some_and(|&index| state.dom.home(made(state, index)).is_some()) {
        state.project.making_whole = true;
        for &index in nodes {
            materialize_lazy_subtree(state, reflection, made(state, index));
        }
        state.project.making_whole = false;
    }
}

/// Makes `target`, an instance made before the import, plan root `index` of import `import`: it
/// takes the node's class, properties, attributes and tags (keeping its stored Name and its children,
/// before which none of the node's come) and stops being a Studio placeholder; then the node's
/// children are made after its own children. A root of a class other than Folder is a lazily
/// imported region of its own (its whole tree is made before it, or anything in it, moves or runs a
/// method that may look below it) and adds no Studio-only children later (the game replaces whatever
/// stood at the path; it merges only folders); a folder stays what a folder bundle's folder was, the
/// place of regions. Returns whether `target` is a region.
fn make_as(state: &mut State, reflection: &Reflection, import: u32, index: u32, target: InstanceId) -> bool {
    let plan = state.project.imports[import as usize].plan.clone();
    let node = &plan.nodes[index as usize];
    state.dom.set_class(reflection, target, node.class);
    let pending = plan.end(index) > index + 1;
    let region = reflection.class_id("Folder") != Some(node.class);
    let instance = state.dom.at_mut(target);
    instance.flags &= !(flags::STUDIO_ONLY | flags::BUNDLE_ROOT);
    if pending {
        instance.flags |= flags::LAZY_PENDING;
    }
    if region {
        instance.flags |= flags::LAZY_REGION | flags::MATERIALIZED;
        instance.set_studio_node(crate::dom::StudioNode::None);
    }
    state.project.imports[import as usize].ids[index as usize] = target;
    if pending {
        state.project.lazy.insert(target, (import, index));
        state.project.lazy_registered = state.project.lazy_registered.wrapping_add(1);
    }
    // (the instances its values reference first, which may make its children)
    let targets: Vec<u32> = plan.references(index).collect();
    for referenced in targets {
        ensure_made(state, reflection, import, referenced);
    }
    let ids = std::mem::take(&mut state.project.imports[import as usize].ids);
    let mut texts = std::mem::take(&mut state.project.imports[import as usize].texts);
    let table = state.project.imports[import as usize].props.clone();
    fill(state, reflection, &plan, index, target, &mut texts, Some(&table), |referenced| ids[referenced as usize]);
    let import_state = &mut state.project.imports[import as usize];
    import_state.ids = ids;
    import_state.texts = texts;
    crate::world::joints::made_in_place(state, reflection, target);
    // its children now, as the import of a folder made its roots at once: a recursive search of it
    // then looks at its own children (a nested bundle's placeholder among them) and not only the plan
    materialize_lazy(state, reflection, target);
    region
}

/// Makes plan node `index` of import `import` (with the children of each of its ancestors on the
/// way) when it is not made yet.
fn ensure_made(state: &mut State, reflection: &Reflection, import: u32, index: u32) {
    let plan = state.project.imports[import as usize].plan.clone();
    let mut chain = Vec::new();
    let mut current = index;
    while state.project.imports[import as usize].ids[current as usize] == UNMADE {
        chain.push(current);
        match plan.nodes[current as usize].parent() {
            Some(parent) => current = parent,
            None => break,
        }
    }
    for &node in chain.iter().rev() {
        let Some(parent) = plan.nodes[node as usize].parent() else { continue };
        let parent_id = state.project.imports[import as usize].ids[parent as usize];
        if parent_id != UNMADE {
            materialize_lazy(state, reflection, parent_id);
        }
    }
}

/// Makes the plan children of a lazily imported instance when they are not made yet.
pub fn materialize_lazy(state: &mut State, reflection: &Reflection, id: InstanceId) {
    let Some((import, index)) = state.project.lazy.remove(&id) else { return };
    state.dom.at_mut(id).set_flag(flags::LAZY_PENDING, false);
    let plan = state.project.imports[import as usize].plan.clone();
    let children: Vec<u32> = plan.children(index).collect();
    make_level(state, reflection, import, id, &children);
}

/// A recursive FindFirstChild / FindFirstChildWhichIsA of `id`, a lazily imported instance whose
/// children are not made yet: the search over its plan, in the order the made instances would be
/// searched (each instance's children, then each child's own search), returning the instance it finds,
/// made with the children of its ancestors. Nothing it passes over is made (nothing below an
/// unmade instance can have changed), so a search of a whole asset tree makes no instance it does not
/// find. None when `id`'s children are made (the caller searches them).
pub fn find_unmade(state: &mut State, reflection: &Reflection, id: InstanceId, matches: impl Fn(&[u8], ClassId) -> bool) -> Option<Option<InstanceId>> {
    find_unmade_at(state, reflection, id, matches, |_| {}).map(|found| found.map(|(child, _)| child))
}

/// As [`find_unmade`], also reporting the size of each list searched without a match and returning the
/// zero-based position of a match among its siblings. A pending subtree can be part of a larger search.
#[doc(hidden)]
pub fn find_unmade_at(state: &mut State, reflection: &Reflection, id: InstanceId, matches: impl Fn(&[u8], ClassId) -> bool, mut exhausted: impl FnMut(usize)) -> Option<Option<(InstanceId, usize)>> {
    let &(import, index) = state.project.lazy.get(&id)?;
    let plan = state.project.imports[import as usize].plan.clone();
    // (the nodes whose children are still to be searched, the next on top: a stack in place of recursion, since a model can nest
    // instances deeper than any thread's stack holds frames for)
    let mut stack = vec![index];
    let (position, found) = loop {
        let Some(node) = stack.pop() else { return Some(None) };
        if let Some(hit) = plan.children(node).enumerate().find(|&(_, child)| matches(plan.bytes(plan.nodes[child as usize].name), plan.nodes[child as usize].class)) {
            break hit;
        }
        let first = stack.len();
        stack.extend(plan.children(node));
        exhausted(stack.len() - first);
        stack[first..].reverse();
    };
    ensure_made(state, reflection, import, found);
    Some(Some((state.project.imports[import as usize].ids[found as usize], position)))
}

/// Makes every lazily imported instance below `root` (and `root`'s own children): what moving or
/// destroying a subtree fires events for and what a method may look at.
pub fn materialize_lazy_subtree(state: &mut State, reflection: &Reflection, root: InstanceId) {
    let mut stack = vec![root];
    while let Some(node) = stack.pop() {
        if state.dom.at(node).has(flags::LAZY_PENDING) {
            materialize_lazy(state, reflection, node);
        }
        let dom = &state.dom;
        stack.extend(dom.at(node).children.iter().copied().filter(|&child| dom.at(child).flags & (flags::LAZY_REGION | flags::LAZY_ABOVE) != 0));
    }
}

/// Before a method of `id` runs: a lazily imported instance's whole import root is made first
/// (the method may look at its descendants, joints or assembly), unless the method only reads the
/// instance itself or finds and lists children, which make what they look at.
pub fn before_method(state: &mut State, reflection: &Reflection, id: InstanceId, method: NameId) {
    if !state.dom.at(id).has(flags::LAZY_REGION) {
        return;
    }
    const READS_ITSELF: &[&str] = &[
        "FindFirstChild", "findFirstChild", "FindFirstChildOfClass", "FindFirstChildWhichIsA", "FindFirstAncestor",
        "FindFirstAncestorOfClass", "FindFirstAncestorWhichIsA", "GetChildren", "getChildren", "children", "GetDescendants",
        "IsA", "isA", "IsDescendantOf", "IsAncestorOf", "GetAttribute", "GetAttributes", "SetAttribute",
        "GetAttributeChangedSignal", "GetPropertyChangedSignal", "HasTag", "GetTags", "AddTag", "RemoveTag", "GetFullName",
        "WaitForChild", "Clone", "clone", "GetDebugId", "QueryDescendants", "FindFirstDescendant", "GetStyled",
    ];
    if READS_ITSELF.contains(&reflection.name(method)) {
        return;
    }
    materialize_region(state, reflection, id);
}

/// Makes every lazily imported instance below `id` and, for one that was imported lazily, the rest
/// of its import root (what references and joints within a model reach): before it moves, as its
/// events and the instances that reference it need.
pub fn materialize_region(state: &mut State, reflection: &Reflection, id: InstanceId) {
    let mut root = id;
    while let Some(parent) = state.dom.at(root).parent.filter(|&parent| state.dom.at(parent).has(flags::LAZY_REGION)) {
        root = parent;
    }
    materialize_lazy_subtree(state, reflection, root);
}

/// ConvertLune for `roots` of a decoded model.
pub fn convert_instances(engine: &Engine, model: &WeakDom, roots: &[Ref], parent: Option<InstanceId>) -> Vec<InstanceId> {
    Arc::new(ModelPlan::new(&engine.reflection, model, roots)).instantiate(engine, parent)
}
