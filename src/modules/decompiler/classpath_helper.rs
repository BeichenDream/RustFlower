//! Port of `ClasspathHelper`.
//!
//! The Java implementation looks methods of JRE classes up through reflection on the bootstrap
//! class loader of the running JVM. Here the class files of the JDK at `JAVA_HOME` are read
//! instead: the `jmods` of the modules defined to the boot loader (JDK 9+) or `rt.jar` (JDK 8).
//! The lookup reproduces `Method.toString().contains(signature)`, so (like in Java) methods with
//! primitive parameter or return types never match.

use foldhash::{HashMap, HashMapExt};
use std::io::Read;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, OnceLock};

use crate::code::code_constants::{ACC_ABSTRACT, ACC_FINAL, ACC_NATIVE, ACC_PRIVATE, ACC_PROTECTED, ACC_PUBLIC, ACC_STATIC, ACC_STRICT, ACC_SYNCHRONIZED, ACC_VARARGS};
use crate::structs::gen::descriptor::MethodDescriptor;
use crate::structs::gen::var_type::{CodeType, VarType};
use crate::structs::struct_class::StructClass;
use crate::util::jrt_finder::OffsetFile;

use crate::util::runtime_pack::{self, BOOT_MODULES};

/// An archive read from its file (the class files are read when needed).
type Archive = zip::ZipArchive<OffsetFile>;

/// A module (or `rt.jar`) of the JDK: its archive is opened when a class of one of its packages is
/// asked for (most of the classes asked for are no JDK classes: none is opened for them).
struct JdkArchive {
  path: PathBuf,
  /// bytes before the zip data
  skip: u64,
  /// the directory of the class files in the archive
  prefix: &'static str,
  archive: Mutex<Option<Archive>>,
}

struct JdkClasses {
  archives: Vec<JdkArchive>,
  /// package (internal name) -> the archives with classes of it, in their order
  packages: HashMap<String, Vec<usize>>,
}

fn open_archive(path: &Path, skip: u64) -> Option<Archive> {
  zip::ZipArchive::new(OffsetFile::open(path, skip).ok()?).ok()
}

/// The package of a class (internal name), "" for the default package.
fn package_of(class: &str) -> &str {
  class.rsplit_once('/').map(|(p, _)| p).unwrap_or("")
}

fn load_jdk() -> Option<JdkClasses> {
  let home = PathBuf::from(std::env::var_os("JAVA_HOME")?);
  let mut candidates: Vec<(PathBuf, u64, &'static str)> = Vec::new();

  let jmods = home.join("jmods");
  if jmods.is_dir() {
    for m in BOOT_MODULES {
      // jmod files are zip files with a 4 byte "JM\x01\x00" header
      candidates.push((jmods.join(format!("{}.jmod", m)), 4, "classes/"));
    }
  } else {
    for rt in [home.join("jre").join("lib").join("rt.jar"), home.join("lib").join("rt.jar")] {
      if open_archive(&rt, 0).is_some() {
        candidates.push((rt, 0, ""));
        break;
      }
    }
  }

  // the packages of the classes of every archive (the archive is not kept)
  let mut archives = Vec::with_capacity(candidates.len());
  let mut packages: HashMap<String, Vec<usize>> = HashMap::new();
  for (path, skip, prefix) in candidates {
    let Some(a) = open_archive(&path, skip) else { continue };
    let i = archives.len();
    for name in a.file_names().filter_map(|n| n.ok()) {
      if let Some(cls) = name.strip_prefix(prefix).and_then(|rest| rest.strip_suffix(".class")) {
        let list = packages.entry(package_of(cls).to_string()).or_default();
        if list.last() != Some(&i) {
          list.push(i);
        }
      }
    }
    archives.push(JdkArchive { path, skip, prefix, archive: Mutex::new(None) });
  }
  Some(JdkClasses { archives, packages })
}

/// The bytes of a JDK class: from the first archive (in their order) that has it.
fn class_bytes(j: &JdkClasses, name: &str) -> Option<Vec<u8>> {
  for i in j.packages.get(package_of(name))? {
    let a = j.archives.get(*i)?;
    let mut guard = a.archive.lock().ok()?;
    if guard.is_none() {
      *guard = open_archive(&a.path, a.skip);
    }
    let Some(archive) = guard.as_mut() else { continue };
    let mut file = match archive.by_name(&format!("{}{}.class", a.prefix, name)) {
      Ok(f) => f,
      Err(_) => continue,
    };
    let mut bytes = Vec::new();
    file.read_to_end(&mut bytes).ok()?;
    return Some(bytes);
  }
  None
}

fn jdk() -> Option<&'static JdkClasses> {
  static JDK: OnceLock<Option<JdkClasses>> = OnceLock::new();
  JDK.get_or_init(load_jdk).as_ref()
}

fn load_class(name: &str) -> Option<Arc<StructClass>> {
  static CLASSES: OnceLock<Mutex<HashMap<String, Option<Arc<StructClass>>>>> = OnceLock::new();
  let cache = CLASSES.get_or_init(|| Mutex::new(HashMap::new()));
  if let Ok(c) = cache.lock() {
    if let Some(v) = c.get(name) {
      return v.clone();
    }
  }
  // the classes of the boot class loader of the Java runtime built into the decompiler, without one
  // those of the runtime at `JAVA_HOME` (read as library classes: their code is not kept)
  let bytes = match runtime_pack::built_in() {
    Some(pack) => pack.boot_class_bytes(name).ok().flatten(),
    None => jdk().and_then(|j| class_bytes(j, name)),
  };
  let res = bytes.and_then(|bytes| StructClass::create(&bytes, false, None, None).ok()).map(Arc::new);
  if let Ok(mut c) = cache.lock() {
    c.insert(name.to_string(), res.clone());
  }
  res
}

/// `Class.getTypeName()` of a descriptor type.
fn type_name(t: &VarType) -> String {
  let base = match t.type_ {
    CodeType::Object => t.val().replace('/', "."),
    CodeType::Byte => "byte".to_string(),
    CodeType::Char => "char".to_string(),
    CodeType::Double => "double".to_string(),
    CodeType::Float => "float".to_string(),
    CodeType::Int => "int".to_string(),
    CodeType::Long => "long".to_string(),
    CodeType::Short => "short".to_string(),
    CodeType::Boolean => "boolean".to_string(),
    CodeType::Void => "void".to_string(),
    _ => t.val().to_string(),
  };
  let mut s = base;
  for _ in 0..t.array_dim.max(0) {
    s.push_str("[]");
  }
  s
}

/// `Modifier.toString(modifiers & Modifier.methodModifiers())`
fn modifiers_string(flags: i32) -> String {
  let mut parts = Vec::new();
  for (f, n) in [
    (ACC_PUBLIC, "public"),
    (ACC_PROTECTED, "protected"),
    (ACC_PRIVATE, "private"),
    (ACC_ABSTRACT, "abstract"),
    (ACC_STATIC, "static"),
    (ACC_FINAL, "final"),
    (ACC_SYNCHRONIZED, "synchronized"),
    (ACC_NATIVE, "native"),
    (ACC_STRICT, "strictfp"),
  ] {
    if flags & f != 0 {
      parts.push(n);
    }
  }
  parts.join(" ")
}

/// `ClasspathHelper.appendType` (the descriptor value, i.e. `I` for `int`)
fn append_type(sb: &mut String, t: &VarType) {
  sb.push_str(&t.val().replace('/', "."));
  for _ in 0..t.array_dim.max(0) {
    sb.push_str("[]");
  }
}

fn build_method_signature(name: &str, md: &MethodDescriptor) -> String {
  let mut sb = String::new();
  append_type(&mut sb, &md.ret);
  sb.push(' ');
  sb.push_str(name);
  sb.push('(');
  let params: Vec<String> = md
    .params
    .iter()
    .map(|p| {
      let mut s = String::new();
      append_type(&mut s, p);
      s
    })
    .collect();
  sb.push_str(&params.join(","));
  sb.push(')');
  sb
}

/// `ClasspathHelper.findMethod(classname, methodName, descriptor)`: whether a matching JRE method
/// exists and is a varargs method (`None` if no method was found).
pub fn find_method_varargs(classname: &str, method_name: &str, descriptor: &MethodDescriptor) -> Option<bool> {
  static CACHE: OnceLock<Mutex<HashMap<String, Option<bool>>>> = OnceLock::new();
  let target_class = classname.replace('/', ".");
  let method_signature = build_method_signature(&format!("{}.{}", target_class, method_name), descriptor);

  let cache = CACHE.get_or_init(|| Mutex::new(HashMap::new()));
  if let Ok(c) = cache.lock() {
    if let Some(v) = c.get(&method_signature) {
      return *v;
    }
  }

  let res = (|| {
    let cls = load_class(classname)?;
    for mt in cls.get_methods().iter() {
      // Class.getMethods(): public methods (the declaring class appears in Method.toString())
      if !mt.has_modifier(ACC_PUBLIC) || mt.name == "<init>" || mt.name == "<clinit>" {
        continue;
      }
      let md = MethodDescriptor::parse(&mt.descriptor).ok()?;
      let mods = modifiers_string(mt.access_flags);
      let params: Vec<String> = md.params.iter().map(type_name).collect();
      let to_string = format!(
        "{}{}{} {}.{}({})",
        mods,
        if mods.is_empty() { "" } else { " " },
        type_name(&md.ret),
        target_class,
        mt.name,
        params.join(",")
      );
      // use contains() to ignore access modifiers and thrown exceptions
      if to_string.contains(&method_signature) {
        return Some(mt.has_modifier(ACC_VARARGS));
      }
    }
    None
  })();

  if let Ok(mut c) = cache.lock() {
    c.insert(method_signature, res);
  }
  res
}
