//! The "Javadoc" and "Markdown Javadoc" test sets of `SingleClassesTest`: they need a javadoc
//! provider object, which can only be passed through the API (not the command line).
//!
//! The class files are `testData/src/java8/pkg/TestJavadoc.java` and `TestMarkdownJavadoc.java`
//! compiled with `javac -g` (JDK 8), the expected output is the `.dec` file of the Java tests.

use std::collections::HashMap;
use std::error::Error;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use rustflower::api::javadoc::{JavadocProvider, JavadocStyle};
use rustflower::fernflower::extern_::logger::PrintStreamLogger;
use rustflower::fernflower::extern_::result_saver::ResultSaver;
use rustflower::fernflower::fernflower::Fernflower;
use rustflower::structs::struct_class::{StructClass, StructField, StructMethod};

/// Collects the decompiled classes by qualified name.
#[derive(Default)]
struct MemorySaver {
  classes: Mutex<HashMap<String, String>>,
}

impl MemorySaver {
  fn put(&self, qualified_name: &str, content: &str) -> rustflower::Result<()> {
    let mut classes = self.classes.lock().map_err(|_| rustflower::DecompError::illegal_state("poisoned"))?;
    classes.insert(qualified_name.to_string(), content.to_string());
    Ok(())
  }
}

impl ResultSaver for MemorySaver {
  fn save_folder(&self, _path: &str) -> rustflower::Result<()> {
    Ok(())
  }

  fn copy_file(&self, _source: &str, _path: &str, _entry_name: &str) -> rustflower::Result<()> {
    Ok(())
  }

  fn save_class_file(&self, _path: &str, qualified_name: &str, _entry_name: &str, content: &str, _mapping: Option<&[i32]>) -> rustflower::Result<()> {
    self.put(qualified_name, content)
  }

  fn create_archive(&self, _path: &str, _archive_name: &str, _manifest: Option<&[u8]>) -> rustflower::Result<()> {
    Ok(())
  }

  fn save_dir_entry(&self, _path: &str, _archive_name: &str, _entry_name: &str) -> rustflower::Result<()> {
    Ok(())
  }

  fn copy_entry(&self, _source: &str, _path: &str, _archive_name: &str, _entry: &str) -> rustflower::Result<()> {
    Ok(())
  }

  fn save_class_entry(
    &self,
    _path: &str,
    _archive_name: &str,
    qualified_name: &str,
    _entry_name: &str,
    content: &str,
    _mapping: Option<&[i32]>,
  ) -> rustflower::Result<()> {
    self.put(qualified_name, content)
  }

  fn close_archive(&self, _path: &str, _archive_name: &str) -> rustflower::Result<()> {
    Ok(())
  }
}

/// The provider of the test sets.
struct TestJavadocProvider {
  style: JavadocStyle,
}

impl JavadocProvider for TestJavadocProvider {
  fn get_class_doc(&self, struct_class: &StructClass) -> Option<String> {
    Some(format!("Class javadoc for '{}'", struct_class.qualified_name))
  }

  fn get_field_doc(&self, _struct_class: &StructClass, struct_field: &StructField) -> Option<String> {
    Some(format!("Field javadoc for '{}'", struct_field.name))
  }

  fn get_method_doc(&self, _struct_class: &StructClass, struct_method: &StructMethod) -> Option<String> {
    Some(format!("Method javadoc for '{}'", struct_method.name))
  }

  fn get_class_javadoc_style(&self, _struct_class: &StructClass) -> JavadocStyle {
    self.style
  }
}

fn data(name: &str) -> PathBuf {
  Path::new(env!("CARGO_MANIFEST_DIR")).join("tests").join("data").join("javadoc").join(name)
}

/// `DecompilerTestFixture.assertFilesEqual`: line separators and surrounding whitespace don't count.
fn normalize(text: &str) -> String {
  text.replace("\r\n", "\n").trim().to_string()
}

/// Decompiles `pkg/<name>` with the options of `DecompilerTestFixture` and the given provider.
fn decompile(name: &str, provider: TestJavadocProvider) -> Result<String, Box<dyn Error>> {
  let mut options: HashMap<String, String> = HashMap::new();
  for (k, v) in [
    ("log-level", "warn"),
    ("decompile-generics", "1"),
    ("remove-synthetic", "1"),
    ("remove-bridge", "1"),
    ("keep-literals", "1"),
    ("__unit_test_mode__", "1"),
    ("new-line-separator", "1"),
    ("error-message", ""),
    ("include-runtime", ""),
  ] {
    options.insert(k.to_string(), v.to_string());
  }

  let saver = Arc::new(MemorySaver::default());
  let logger = Arc::new(PrintStreamLogger::new(Box::new(std::io::stderr())));
  let mut fernflower = Fernflower::new(saver.clone(), &options, logger)?;
  fernflower.context().extensions.write().map_err(|_| "poisoned extensions")?.javadoc_provider = Some(Arc::new(provider));
  fernflower.add_source_file(&data(&format!("{}.class", name)))?;
  fernflower.decompile_context()?;
  fernflower.clear_context();

  let classes = saver.classes.lock().map_err(|_| "poisoned saver")?;
  let qualified_name = format!("pkg/{}", name);
  Ok(classes.get(&qualified_name).cloned().ok_or_else(|| format!("{} was not decompiled", qualified_name))?)
}

/// Runs a test on a thread with the stack size of the command line decompiler.
fn run(name: &'static str, style: JavadocStyle) -> Result<(), Box<dyn Error>> {
  let worker = std::thread::Builder::new()
    .stack_size(64 * 1024 * 1024)
    .spawn(move || decompile(name, TestJavadocProvider { style }).map_err(|e| e.to_string()))?;
  let produced = worker.join().map_err(|_| "the decompiler thread failed")??;
  let expected = std::fs::read_to_string(data(&format!("{}.dec", name)))?;
  assert_eq!(normalize(&produced), normalize(&expected));
  Ok(())
}

#[test]
fn javadoc() -> Result<(), Box<dyn Error>> {
  run("TestJavadoc", JavadocStyle::Html)
}

#[test]
fn markdown_javadoc() -> Result<(), Box<dyn Error>> {
  run("TestMarkdownJavadoc", JavadocStyle::Markdown)
}
