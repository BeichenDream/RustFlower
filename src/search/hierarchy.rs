use std::hash::BuildHasher;
use std::ops::Range;

use arcstr::ArcStr;
use fixedbitset::FixedBitSet;
use foldhash::fast::RandomState;
use hashbrown::{HashMap, HashSet, HashTable};
use indexmap::{IndexMap, IndexSet};
use regex::Regex;
use zerocopy::byteorder::little_endian::U32;
use serde::Serialize;
use crate::code::code_constants::{ACC_ABSTRACT, ACC_INTERFACE, ACC_PRIVATE, ACC_PROTECTED, ACC_PUBLIC, ACC_STATIC};
use crate::structs::struct_class::StructClass;
use crate::DecompError;

use super::flat::{catalog::{method_name_hash, Catalog}, FlatCollection};
use super::model::{DescriptorMatch, Hit, ReferencePattern, Result, Target};
use super::modifiers;

type TypeId = usize;
type Signature = (u32, u32);
type MethodDeclaration = (Signature, i32);

#[derive(Clone, Copy)]
struct MethodQuery<'a> {
  name: &'a str,
  descriptor: &'a str,
  hash: u32,
  signature: Option<Signature>,
}

fn invalid_id() -> DecompError {
  DecompError::index("invalid hierarchy index ID")
}

#[derive(Clone, Copy)]
struct Declaration {
  owner: TypeId,
  flags: i32,
}

impl Declaration {
  fn virtual_method(self) -> bool {
    self.flags & (ACC_PRIVATE | ACC_STATIC) == 0
  }

  fn abstract_method(self) -> bool {
    self.flags & ACC_ABSTRACT != 0
  }
}

#[derive(Default)]
struct Type {
  definition: Option<Definition>,
  children: Range<usize>,
}

enum TypeName {
  Owned(ArcStr),
  Flat { archive: usize, name: U32 },
}

struct NamedType {
  hash: u64,
  name: TypeName,
  node: Type,
}

struct Definition {
  jar: usize,
  source: DefinitionSource,
  flags: i32,
  parent: Option<TypeId>,
  interfaces: Box<[TypeId]>,
}

enum DefinitionSource {
  Owned { entry: ArcStr, methods: Arc<[MethodDeclaration]> },
  Flat { archive: usize, class: u32 },
}

impl Definition {
  fn interface(&self) -> bool {
    self.flags & ACC_INTERFACE != 0
  }

  fn parents(&self) -> impl Iterator<Item = TypeId> + '_ {
    self.parent.into_iter().chain(self.interfaces.iter().copied())
  }
}

#[derive(Default)]
pub struct Hierarchy {
  types: Vec<NamedType>,
  type_index: HashTable<TypeId>,
  type_hasher: RandomState,
  names: IndexSet<ArcStr, RandomState>,
  catalog: Option<IndexMap<ArcStr, CatalogEntry, RandomState>>,
  archives: Vec<Arc<FlatCollection>>,
  children: Vec<TypeId>,
}

#[derive(Clone)]
pub struct CatalogEntry {
  class: TypeId,
  flags: i32,
  methods: Arc<[MethodDeclaration]>,
  pub enclosing: Option<ArcStr>,
}

#[derive(Serialize)]
pub struct ClassInfo<'a> {
  pub jar: usize,
  pub entry: &'a str,
  pub name: &'a str,
  #[serde(rename = "modifiers", serialize_with = "modifiers::serialize_class")]
  pub access_flags: i32,
}

#[derive(Serialize)]
pub struct MethodInfo<'a> {
  pub jar: usize,
  pub entry: &'a str,
  pub owner: &'a str,
  pub name: &'a str,
  pub descriptor: &'a str,
  #[serde(rename = "modifiers", serialize_with = "modifiers::serialize_method")]
  pub access_flags: i32,
}

impl Hierarchy {
  pub fn with_catalog() -> Self {
    Self {
      catalog: Some(IndexMap::default()),
      ..Self::default()
    }
  }

  pub fn add(&mut self, jar: usize, entry: &str, class: &StructClass) -> Result<()> {
    let name = class.qualified_name.as_str();
    if name == "module-info" {
      return Ok(());
    }
    let id = self.type_id(name);
    let versioned = |entry: &str| entry.starts_with("META-INF/versions/");
    // Use classpath order for duplicate names and prefer the base entry within a JAR.
    let shadowed = self
      .definition(id)
      .is_some_and(|old| (old.jar, versioned(self.entry(old).unwrap_or_default())) <= (jar, versioned(entry)));
    if shadowed && self.catalog.is_none() {
      return Ok(());
    }
    let mut methods = Vec::with_capacity(class.get_methods().len());
    for method in class.get_methods() {
      if self.catalog.is_some() || !method.name.starts_with('<') {
        let signature = (self.name_id(&method.name)?, self.name_id(&method.descriptor)?);
        methods.push((signature, method.access_flags));
      }
    }
    methods.sort_unstable_by_key(|(signature, _)| *signature);
    let methods: Arc<[_]> = methods.into();
    let entry = ArcStr::from(entry);
    if let Some(catalog) = &mut self.catalog {
      let inner = class.attributes.inner_classes().and_then(|entries| entries.iter().find(|inner| inner.inner_name == name));
      let enclosing = class.attributes.enclosing_method().map(|method| method.class_name.as_str()).or_else(|| {
        inner?.enclosing_name.as_deref()
      });
      catalog.insert(
        entry.clone(),
        CatalogEntry {
          class: id,
          flags: modifiers::class_flags(class.access_flags, inner),
          methods: Arc::clone(&methods),
          enclosing: enclosing.map(ArcStr::from),
        },
      );
    }
    if shadowed {
      return Ok(());
    }
    // The Object superclass field of an interface is a class-file convention.
    let parent = if class.access_flags & ACC_INTERFACE == 0 {
      class.super_class_name().map(|name| self.type_id(name))
    } else {
      None
    };
    let interfaces = class.get_interface_names().iter().map(|name| self.type_id(name)).collect();
    let node = &mut self.types.get_mut(id).ok_or_else(invalid_id)?.node;
    node.definition = Some(Definition {
      jar,
      source: DefinitionSource::Owned { entry, methods },
      flags: class.access_flags,
      parent,
      interfaces,
    });
    Ok(())
  }

  /// Merge one archive's parsed definitions into the active classpath.
  /// The caller appends archives in classpath order before building reverse edges.
  pub fn append_archive(&mut self, jar: usize, archive: &Self) -> Result<()> {
    let archive_start = self.archives.len();
    self.archives.extend(archive.archives.iter().cloned());
    let types = archive
      .types
      .iter()
      .map(|item| -> Result<_> {
        let name = archive.type_name(&item.name).ok_or_else(invalid_id)?;
        Ok(self.intern_type(name, || match &item.name {
          TypeName::Owned(name) => TypeName::Owned(name.clone()),
          TypeName::Flat { archive, name } => TypeName::Flat { archive: archive_start + archive, name: *name },
        }))
      })
      .collect::<Result<Vec<_>>>()?;
    let names: Vec<_> = archive.names.iter().map(|name| self.name_id(name)).collect::<Result<_>>()?;
    let type_at = |id| types.get(id).copied().ok_or_else(invalid_id);
    let name_at = |id: u32| names.get(id as usize).copied().ok_or_else(invalid_id);
    for (&id, item) in types.iter().zip(&archive.types) {
      let Some(definition) = &item.node.definition else { continue };
      let node = &mut self.types.get_mut(id).ok_or_else(invalid_id)?.node;
      if node.definition.is_some() {
        continue;
      }
      let source = match &definition.source {
        DefinitionSource::Owned { entry, methods } => {
          let mut methods: Vec<_> = methods.iter()
            .map(|&((name, descriptor), flags)| -> Result<_> { Ok(((name_at(name)?, name_at(descriptor)?), flags)) })
            .collect::<Result<_>>()?;
          methods.sort_unstable_by_key(|(signature, _)| *signature);
          DefinitionSource::Owned { entry: entry.clone(), methods: methods.into() }
        }
        DefinitionSource::Flat { archive, class } => DefinitionSource::Flat { archive: archive_start + archive, class: *class },
      };
      node.definition = Some(Definition {
        jar,
        source,
        flags: definition.flags,
        parent: definition.parent.map(type_at).transpose()?,
        interfaces: definition.interfaces.iter().copied().map(type_at).collect::<std::result::Result<_, _>>()?,
      });
    }
    Ok(())
  }

  pub(super) fn append_catalog(&mut self, jar: usize, archive: &Arc<FlatCollection>, catalog: &Catalog<'_>) -> Result<()> {
    let archive_index = self.archives.len();
    self.archives.push(archive.clone());
    let mut types = vec![usize::MAX; catalog.name_count()];
    for class in catalog.active_classes() {
      let mut type_id = |hierarchy: &mut Self, name: U32, text: Option<&str>| -> Result<TypeId> {
        let slot = types.get_mut(name.get() as usize).ok_or_else(invalid_id)?;
        if *slot == usize::MAX {
          let text = text.or_else(|| catalog.name(name)).ok_or_else(invalid_id)?;
          *slot = hierarchy.intern_type(text, || TypeName::Flat { archive: archive_index, name });
        }
        Ok(*slot)
      };
      let id = type_id(self, class.name_id(), Some(class.name))?;
      if self.definition(id).is_some() {
        continue;
      }
      let (parent, interfaces) = catalog.parents(class);
      let parent = parent.map(|name| type_id(self, name, None)).transpose()?;
      let mut interface_ids = Vec::with_capacity(interfaces.len());
      for &name in interfaces {
        interface_ids.push(type_id(self, name, None)?);
      }
      let node = &mut self.types.get_mut(id).ok_or_else(invalid_id)?.node;
      node.definition = Some(Definition {
        jar,
        source: DefinitionSource::Flat { archive: archive_index, class: class.id },
        flags: class.flags,
        parent,
        interfaces: interface_ids.into_boxed_slice(),
      });
    }
    Ok(())
  }

  pub(super) fn reserve_catalogs(&mut self, mut active_counts: impl Iterator<Item = usize>) -> Result<()> {
    let types = active_counts.try_fold(0usize, usize::checked_add).ok_or_else(invalid_id)?;
    // Leave room for referenced types whose definitions are outside the loaded classpath.
    let capacity = types.checked_add(types.div_ceil(8)).ok_or_else(invalid_id)?;
    self.types.try_reserve_exact(capacity)?;
    let nodes = &self.types;
    self.type_index.try_reserve(capacity, |&id| nodes.get(id).map_or(0, |node| node.hash))
      .map_err(|error| DecompError::io(format!("could not reserve the hierarchy lookup table: {error:?}")))?;
    Ok(())
  }

  pub fn catalog(&self) -> impl Iterator<Item = (&ArcStr, &CatalogEntry)> {
    self.catalog.iter().flat_map(|entries| entries.iter())
  }

  pub fn catalog_entry(&self, entry: &str) -> Option<&CatalogEntry> {
    self.catalog.as_ref()?.get(entry)
  }

  pub fn class_name(&self, entry: &CatalogEntry) -> &str {
    self.name(entry.class)
  }

  pub fn library_entry(&self, class: &str) -> Option<&str> {
    let id = self.find_type(class)?;
    self.entry(self.definition(id)?)
  }

  pub fn active_class(&self, class: &str) -> Option<(usize, &str)> {
    let definition = self.definition(self.find_type(class)?)?;
    Some((definition.jar, self.entry(definition)?))
  }

  pub(super) fn is_active_call_site(&self, owner: &str, jar: usize, class_id: u32, entry: &str) -> bool {
    self.find_type(owner).and_then(|id| self.definition(id)).is_some_and(|definition| {
      definition.jar == jar && (matches!(&definition.source, DefinitionSource::Flat { class, .. } if *class == class_id)
        || self.entry(definition) == Some(entry))
    })
  }

  pub fn method_location(&self, owner: &str, name: &str, descriptor: &str) -> Option<(usize, &str)> {
    let (id, signature) = self.method_key(owner, name, descriptor)?;
    self.declared(id, signature)?;
    let definition = self.definition(id)?;
    Some((definition.jar, self.entry(definition)?))
  }

  pub(super) fn call_declaration(&self, owner: &str, name: &str, descriptor: &str) -> Option<(usize, &str, &str)> {
    let (id, signature) = self.method_key(owner, name, descriptor)?;
    let method = if name.starts_with('<') { self.declared(id, signature)? } else { self.resolve(id, signature)? };
    let definition = self.definition(method.owner)?;
    Some((definition.jar, self.entry(definition)?, self.name(method.owner)))
  }

  pub(super) fn resolved_method_owner(&self, owner: &str, name: &str, descriptor: &str) -> Option<&str> {
    if name.starts_with('<') {
      return None;
    }
    let (id, signature) = self.method_key(owner, name, descriptor)?;
    let method = self.resolve(id, signature)?;
    method.virtual_method().then(|| self.name(method.owner))
  }

  fn method_key<'a>(&self, owner: &str, name: &'a str, descriptor: &'a str) -> Option<(TypeId, MethodQuery<'a>)> {
    let id = self.find_type(owner)?;
    let name_id = self.names.get_index_of(name).and_then(|index| u32::try_from(index).ok());
    let desc_id = self.names.get_index_of(descriptor).and_then(|index| u32::try_from(index).ok());
    let signature = name_id.zip(desc_id);
    (signature.is_some() || !self.archives.is_empty())
      .then(|| (id, MethodQuery { name, descriptor, hash: method_name_hash(name), signature }))
  }

  pub fn list_classes<'a>(&'a self, jar: usize, prefix: &str, output: &mut Vec<ClassInfo<'a>>) {
    self.list_classes_matching(jar, prefix, None, output);
  }

  pub(super) fn list_classes_matching<'a>(&'a self, jar: usize, prefix: &str, filter: Option<&Regex>, output: &mut Vec<ClassInfo<'a>>) {
    for (entry, item) in self.catalog() {
      let name = self.class_name(item);
      if name.starts_with(prefix) && filter.is_none_or(|filter| filter.is_match(name)) {
        output.push(ClassInfo {
          jar,
          entry,
          name,
          access_flags: item.flags,
        });
      }
    }
  }

  pub fn list_methods<'a>(&'a self, jar: usize, owner: Option<&str>, entry_filter: Option<&str>, lower_filter: &str, output: &mut Vec<MethodInfo<'a>>) {
    for (entry, item) in self.catalog() {
      let class = self.class_name(item);
      if owner.is_some_and(|owner| owner != class) || entry_filter.is_some_and(|path| path != entry.as_str()) {
        continue;
      }
      for &((name, descriptor), access_flags) in item.methods.iter() {
        let Some(name) = self.names.get_index(name as usize) else { continue };
        if lower_filter.is_empty() || name.to_lowercase().contains(lower_filter) {
          let Some(descriptor) = self.names.get_index(descriptor as usize) else {
            continue;
          };
          output.push(MethodInfo {
            jar,
            entry,
            owner: class,
            name,
            descriptor,
            access_flags,
          });
        }
      }
    }
  }

  pub fn finish(mut self) -> Result<Self> {
    // Pack the reverse edges into one array, in classpath order within each parent.
    let mut offsets = vec![0; self.types.len()];
    for def in self.types.iter().filter_map(|item| item.node.definition.as_ref()) {
      for parent in def.parents() {
        *offsets.get_mut(parent).ok_or_else(invalid_id)? += 1;
      }
    }
    let mut end = 0;
    for (item, count) in self.types.iter_mut().zip(&mut offsets) {
      let start = end;
      end += *count;
      item.node.children = start..end;
      *count = start;
    }
    self.children.resize(end, 0);
    for (child, item) in self.types.iter().enumerate() {
      if let Some(def) = &item.node.definition {
        for parent in def.parents() {
          let offset = offsets.get_mut(parent).ok_or_else(invalid_id)?;
          *self.children.get_mut(*offset).ok_or_else(invalid_id)? = child;
          *offset += 1;
        }
      }
    }
    if self.types.capacity().saturating_sub(self.types.len()) > self.types.len() / 8 {
      self.types.shrink_to_fit();
    }
    Ok(self)
  }

  pub fn subtypes(&self, owner: &str, direct: bool, include_interfaces: bool) -> Vec<Hit> {
    self.subtype_definitions(owner, direct, include_interfaces).filter_map(|(name, def)| {
      Some(Hit::Subtype {
        jar: def.jar,
        entry: self.entry(def)?.to_owned(),
        name: self.type_name(name)?.to_owned(),
        interface: def.interface(),
        abstract_: def.flags & ACC_ABSTRACT != 0,
      })
    }).collect()
  }

  // Sessions are built from flat catalogs. Retain only active class IDs, so pages can
  // skip whole archives without reading their entry paths or resolving names.
  pub(super) fn subtype_classes(
    &self, owner: &str, direct: bool, include_interfaces: bool,
  ) -> Result<foldhash::HashMap<usize, Vec<u32>>> {
    let mut groups: foldhash::HashMap<usize, Vec<u32>> = foldhash::HashMap::default();
    for (_, def) in self.subtype_definitions(owner, direct, include_interfaces) {
      let DefinitionSource::Flat { class, .. } = def.source else { return Err(invalid_id().into()) };
      groups.entry(def.jar).or_default().push(class);
    }
    Ok(groups)
  }

  fn subtype_definitions(
    &self, owner: &str, direct: bool, include_interfaces: bool,
  ) -> impl Iterator<Item = (&TypeName, &Definition)> {
    let root = self.find_type(owner);
    let children = root.filter(|_| direct).and_then(|id| self.types.get(id))
      .and_then(|node| self.children.get(node.node.children.clone())).unwrap_or_default();
    let descendants = root.filter(|_| !direct).map(|id| self.walk(id, Edges::Children)).unwrap_or_default();
    children.iter().copied().chain(descendants).filter_map(move |id| {
      let node = self.types.get(id)?;
      let def = node.node.definition.as_ref()?;
      (Some(id) != root && (include_interfaces || !def.interface())).then_some((&node.name, def))
    })
  }

  pub fn dispatch_targets<'a>(&'a self, pattern: ReferencePattern<'a>) -> Vec<Target<'a>> {
    let target = pattern.target;
    if target.name.starts_with('<') {
      return Vec::new();
    }
    let at_descriptor = |descriptor: &'a str| {
      let target = Target { descriptor, ..target };
      self.dispatch_owners(target).into_iter().map(move |owner| Target { owner, ..target })
    };
    if pattern.descriptor_match == DescriptorMatch::Exact {
      return at_descriptor(target.descriptor).collect();
    }

    let Some(root) = self.find_type(target.owner) else {
      return Vec::new();
    };
    let name_id = self.names.get_index_of(target.name).and_then(|id| u32::try_from(id).ok());
    let hash = method_name_hash(target.name);
    let mut descriptors = Vec::new();
    for definition in self.walk(root, Edges::Parents).into_iter().filter_map(|id| self.definition(id)) {
      match &definition.source {
        DefinitionSource::Owned { methods, .. } => {
          let Some(name) = name_id else { continue };
          let start = methods.partition_point(|((method, _), _)| *method < name);
          let methods = methods.iter().skip(start).take_while(|((method, _), _)| *method == name);
          descriptors.extend(methods.filter_map(|((_, descriptor), _)| self.names.get_index(*descriptor as usize).map(ArcStr::as_str)));
        }
        DefinitionSource::Flat { archive, class } => {
          if let Some(methods) = self.archives.get(*archive).and_then(|index| index.named_methods(*class, target.name, hash)) {
            descriptors.extend(methods.filter_map(|(descriptor, _)| std::str::from_utf8(descriptor).ok()));
          }
        }
      }
    }
    descriptors.sort_unstable();
    descriptors.dedup();
    let mut targets: Vec<_> = descriptors.into_iter()
      .filter(|descriptor| pattern.matches_descriptor(descriptor))
      .flat_map(at_descriptor)
      .collect();
    targets.sort_unstable();
    targets.dedup();
    targets
  }

  /// Symbolic owners (besides the exact owner) whose virtual calls can select the target.
  fn dispatch_owners(&self, target: Target<'_>) -> Vec<&str> {
    let Some((root, signature)) = self.method_key(target.owner, target.name, target.descriptor) else {
      return Vec::new();
    };
    let Some(target) = self.resolve(root, signature) else { return Vec::new() };
    if !target.virtual_method() {
      return Vec::new();
    }

    let abstract_target = target.abstract_method();
    let mut owners = HashSet::with_hasher(RandomState::default());
    let mut resolved = HashMap::with_hasher(RandomState::default());
    for receiver in self.walk(root, Edges::Children) {
      let Some(definition) = self.definition(receiver) else { continue };
      // A subinterface can reference an inherited abstract declaration without a loaded implementation.
      if abstract_target && receiver != root {
        let inherited = resolved.entry(receiver).or_insert_with(|| self.resolve(receiver, signature));
        if inherited.is_some_and(|method| method.owner == target.owner) {
          owners.insert(receiver);
        }
      }
      if definition.flags & (ACC_ABSTRACT | ACC_INTERFACE) != 0 {
        continue;
      }
      let chain = self.class_chain(receiver);
      let ancestors = self.walk(receiver, Edges::Parents);
      let mut default = None;
      let mut visible_override = None;
      let mut select = |method: Declaration| {
        // A public/protected declaration uses the same class-chain selection for this receiver.
        let class_method = if method.flags & (ACC_PUBLIC | ACC_PROTECTED) != 0 {
          *visible_override.get_or_insert_with(|| self.select_class(&chain, signature, method))
        } else {
          self.select_class(&chain, signature, method)
        };
        class_method
          .or_else(|| *default.get_or_insert_with(|| self.select_default(&ancestors, signature)))
          .filter(|method| !method.abstract_method())
      };
      let Some(selected_target) = select(target) else { continue };
      if !abstract_target && selected_target.owner != target.owner {
        continue;
      }
      for &owner in &ancestors {
        if owner == root || owners.contains(&owner) {
          continue;
        }
        if selected_target.flags & ACC_PUBLIC == 0 && self.definition(owner).is_some_and(Definition::interface) {
          continue;
        }
        let Some(method) = *resolved.entry(owner).or_insert_with(|| self.resolve(owner, signature)) else {
          continue;
        };
        if !method.virtual_method() {
          continue;
        }
        if select(method).is_some_and(|method| method.owner == selected_target.owner) {
          owners.insert(owner);
        }
      }
    }
    let mut owners: Vec<_> = owners.into_iter().map(|id| self.name(id)).collect();
    owners.sort_unstable();
    owners
  }

  fn type_id(&mut self, name: &str) -> TypeId {
    self.intern_type(name, || TypeName::Owned(ArcStr::from(name)))
  }

  fn intern_type(&mut self, name: &str, store: impl FnOnce() -> TypeName) -> TypeId {
    let hash = self.type_hasher.hash_one(name);
    if let Some(id) = self.find_type_with_hash(name, hash) {
      return id;
    }
    let id = self.types.len();
    self.types.push(NamedType { hash, name: store(), node: Type::default() });
    let nodes = &self.types;
    self.type_index.insert_unique(hash, id, |&id| nodes.get(id).map_or(0, |node| node.hash));
    id
  }

  fn find_type(&self, name: &str) -> Option<TypeId> {
    self.find_type_with_hash(name, self.type_hasher.hash_one(name))
  }

  fn find_type_with_hash(&self, name: &str, hash: u64) -> Option<TypeId> {
    self.type_index.find(hash, |&id| self.types.get(id).is_some_and(|node| {
      node.hash == hash && self.type_name_bytes(&node.name) == Some(name.as_bytes())
    })).copied()
  }

  fn type_name_bytes<'a>(&'a self, name: &'a TypeName) -> Option<&'a [u8]> {
    match name {
      TypeName::Owned(name) => Some(name.as_bytes()),
      TypeName::Flat { archive, name } => self.archives.get(*archive)?.name_bytes(*name),
    }
  }

  fn type_name<'a>(&'a self, name: &'a TypeName) -> Option<&'a str> {
    std::str::from_utf8(self.type_name_bytes(name)?).ok()
  }

  fn name_id(&mut self, name: &ArcStr) -> Result<u32> {
    let id = self.names.get_index_of(name).unwrap_or_else(|| self.names.insert_full(name.clone()).0);
    Ok(u32::try_from(id)?)
  }

  fn name(&self, id: TypeId) -> &str {
    // Every TypeId comes from the interner above.
    self.types.get(id).and_then(|node| self.type_name(&node.name)).unwrap_or_default()
  }

  fn definition(&self, id: TypeId) -> Option<&Definition> {
    self.types.get(id)?.node.definition.as_ref()
  }

  fn entry<'a>(&'a self, definition: &'a Definition) -> Option<&'a str> {
    match &definition.source {
      DefinitionSource::Owned { entry, .. } => Some(entry),
      DefinitionSource::Flat { archive, class } => self.archives.get(*archive)?.entry_name(*class),
    }
  }

  fn declared(&self, owner: TypeId, query: MethodQuery<'_>) -> Option<Declaration> {
    let flags = match &self.definition(owner)?.source {
      DefinitionSource::Owned { methods, .. } => {
        let index = methods.binary_search_by_key(&query.signature?, |row| row.0).ok()?;
        methods.get(index)?.1
      }
      DefinitionSource::Flat { archive, class } => self.archives.get(*archive)?.named_methods(*class, query.name, query.hash)?
        .find_map(|(descriptor, flags)| (descriptor == query.descriptor.as_bytes()).then_some(flags))?,
    };
    Some(Declaration { owner, flags })
  }

  fn walk(&self, start: TypeId, edges: Edges) -> Vec<TypeId> {
    // Child walks may visit most of the classpath. Parent walks are usually short
    // and occur once per receiver during dispatch, so keep their storage sparse.
    let mut dense = matches!(edges, Edges::Children).then(|| FixedBitSet::with_capacity(self.types.len()));
    let mut sparse = HashSet::with_hasher(RandomState::default());
    let mut visit = |id| match &mut dense {
      Some(bits) => !bits.put(id),
      None => sparse.insert(id),
    };
    visit(start);
    let mut types = vec![start];
    let mut index = 0;
    while let Some(&id) = types.get(index) {
      let mut push = |next| {
        if visit(next) {
          types.push(next);
        }
      };
      match edges {
        Edges::Children => {
          if let Some(item) = self.types.get(id) {
            self.children.get(item.node.children.clone()).unwrap_or_default().iter().copied().for_each(push);
          }
        }
        Edges::Parents => {
          if let Some(def) = self.definition(id) {
            def.parents().for_each(&mut push);
          }
        }
      }
      index += 1;
    }
    types
  }

  fn class_chain(&self, id: TypeId) -> Vec<TypeId> {
    let mut chain = Vec::new();
    let mut next = Some(id);
    while let Some(id) = next {
      if chain.contains(&id) {
        break;
      }
      chain.push(id);
      next = self.definition(id).and_then(|def| def.parent);
    }
    chain
  }

  fn resolve(&self, owner: TypeId, signature: MethodQuery<'_>) -> Option<Declaration> {
    if self.definition(owner)?.interface() {
      if let Some(method) = self.declared(owner, signature) {
        return Some(method);
      }
      if let Some(method) = self.find_type("java/lang/Object").and_then(|id| self.declared(id, signature)) {
        if method.virtual_method() && method.flags & ACC_PUBLIC != 0 {
          return Some(method);
        }
      }
    } else if let Some(method) = self.class_chain(owner).into_iter().find_map(|id| self.declared(id, signature)) {
      return Some(method);
    }
    let ancestors = self.walk(owner, Edges::Parents);
    self.select_default(&ancestors, signature).or_else(|| {
      ancestors.into_iter().skip(1).find_map(|id| {
        self
          .definition(id)
          .filter(|def| def.interface())
          .and_then(|_| self.declared(id, signature))
          .filter(|method| method.virtual_method())
      })
    })
  }

  fn select_class(&self, chain: &[TypeId], signature: MethodQuery<'_>, resolved: Declaration) -> Option<Declaration> {
    let visible = ACC_PUBLIC | ACC_PROTECTED;
    if resolved.flags & visible != 0 {
      return chain
        .iter()
        .filter_map(|&id| self.declared(id, signature))
        .find(|method| method.virtual_method());
    }

    // A package-private declaration is overridden within its package. An
    // intervening public/protected override can then widen that override chain.
    let end = chain.iter().position(|&id| id == resolved.owner)?;
    let resolved_package = package(self.name(resolved.owner));
    let mut widened = false;
    let mut selected = resolved;
    for &id in chain.get(..end)?.iter().rev() {
      if let Some(method) = self.declared(id, signature) {
        if method.virtual_method() && (widened || package(self.name(id)) == resolved_package) {
          widened |= method.flags & visible != 0;
          selected = method;
        }
      }
    }
    Some(selected)
  }

  fn select_default(&self, ancestors: &[TypeId], signature: MethodQuery<'_>) -> Option<Declaration> {
    let declarations: Vec<_> = ancestors
      .iter()
      .filter(|&&id| self.definition(id).is_some_and(Definition::interface))
      .filter_map(|&id| self.declared(id, signature))
      .filter(|method| method.virtual_method())
      .collect();
    let mut maximal = declarations.iter().copied().filter(|method| {
      !method.abstract_method()
        && !declarations
          .iter()
          .any(|other| other.owner != method.owner && self.walk(other.owner, Edges::Parents).contains(&method.owner))
    });
    let selected = maximal.next()?;
    maximal.next().is_none().then_some(selected)
  }
}

fn package(class: &str) -> &str {
  class.rsplit_once('/').map_or("", |(package, _)| package)
}

enum Edges {
  Children,
  Parents,
}
use std::sync::Arc;
