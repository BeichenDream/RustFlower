//! Port of `IFernflowerPreferences`: option keys, metadata and default values.

use foldhash::{HashMap, HashMapExt};

/// Remove Bridge Methods
pub const REMOVE_BRIDGE: &str = "remove-bridge";
/// Remove Synthetic Methods And Fields
pub const REMOVE_SYNTHETIC: &str = "remove-synthetic";
/// Decompile Inner Classes
pub const DECOMPILE_INNER: &str = "decompile-inner";
/// Decompile Java 4 class references
pub const DECOMPILE_CLASS_1_4: &str = "decompile-java4";
/// Decompile Assertions
pub const DECOMPILE_ASSERTIONS: &str = "decompile-assert";
/// Hide Empty super()
pub const HIDE_EMPTY_SUPER: &str = "hide-empty-super";
/// Hide Default Constructor
pub const HIDE_DEFAULT_CONSTRUCTOR: &str = "hide-default-constructor";
/// Decompile Generics
pub const DECOMPILE_GENERIC_SIGNATURES: &str = "decompile-generics";
/// Incorporate returns in try-catch blocks
pub const INCORPORATE_RETURNS: &str = "incorporate-returns";
/// Ensure synchronized ranges are complete
pub const ENSURE_SYNCHRONIZED_MONITOR: &str = "ensure-synchronized-monitors";
/// Decompile Enums
pub const DECOMPILE_ENUM: &str = "decompile-enums";
/// Decompile Preview Features
pub const DECOMPILE_PREVIEW: &str = "decompile-preview";
/// Remove reference getClass()
pub const REMOVE_GET_CLASS_NEW: &str = "remove-getclass";
/// Keep Literals As Is
pub const LITERALS_AS_IS: &str = "keep-literals";
/// Represent boolean as 0/1
pub const BOOLEAN_TRUE_ONE: &str = "boolean-as-int";
/// ASCII String Characters
pub const ASCII_STRING_CHARACTERS: &str = "ascii-strings";
/// Synthetic Not Set
pub const SYNTHETIC_NOT_SET: &str = "synthetic-not-set";
/// Treat Undefined Param Type As Object
pub const UNDEFINED_PARAM_TYPE_OBJECT: &str = "undefined-as-object";
/// Use LVT Names
pub const USE_DEBUG_VAR_NAMES: &str = "use-lvt-names";
/// Use Method Parameters
pub const USE_METHOD_PARAMETERS: &str = "use-method-parameters";
/// Remove Empty try-catch blocks
pub const REMOVE_EMPTY_RANGES: &str = "remove-empty-try-catch";
/// Decompile Finally
pub const FINALLY_DEINLINE: &str = "decompile-finally";
/// Decompile Lambdas as Anonymous Classes
pub const LAMBDA_TO_ANONYMOUS_CLASS: &str = "lambda-to-anonymous-class";
/// Bytecode to Source Mapping
pub const BYTECODE_SOURCE_MAPPING: &str = "bytecode-source-mapping";
/// Dump Code Lines
pub const DUMP_CODE_LINES: &str = "dump-code-lines";
/// Ignore Invalid Bytecode
pub const IGNORE_INVALID_BYTECODE: &str = "ignore-invalid-bytecode";
/// Verify Anonymous Classes
pub const VERIFY_ANONYMOUS_CLASSES: &str = "verify-anonymous-classes";
/// Ternary Constant Simplification
pub const TERNARY_CONSTANT_SIMPLIFICATION: &str = "ternary-constant-simplification";
/// Pattern Matching
pub const PATTERN_MATCHING: &str = "pattern-matching";
/// Try-Loop fix
pub const TRY_LOOP_FIX: &str = "try-loop-fix";
/// [Experimental] Ternary In If Conditions
pub const TERNARY_CONDITIONS: &str = "ternary-in-if";
/// Decompile Switch Expressions
pub const SWITCH_EXPRESSIONS: &str = "decompile-switch-expressions";
/// [Debug] Show hidden statements
pub const SHOW_HIDDEN_STATEMENTS: &str = "show-hidden-statements";
/// Override Annotation
pub const OVERRIDE_ANNOTATION: &str = "override-annotation";
/// Second-Pass Stack Simplification
pub const SIMPLIFY_STACK_SECOND_PASS: &str = "simplify-stack";
/// [Experimental] Verify Variable Merges
pub const VERIFY_VARIABLE_MERGES: &str = "verify-merges";
/// [Experimental] Verify Pre Post Variable Merges
pub const VERIFY_PRE_POST_VARIABLE_MERGES: &str = "verify-pre-post-merges";
/// [Experimental] Use old try deduplication
pub const OLD_TRY_DEDUP: &str = "old-try-dedup";
/// Include Entire Classpath
pub const INCLUDE_ENTIRE_CLASSPATH: &str = "include-classpath";
/// Include Java Runtime
pub const INCLUDE_JAVA_RUNTIME: &str = "include-runtime";
/// Explicit Generic Arguments
pub const EXPLICIT_GENERIC_ARGUMENTS: &str = "explicit-generics";
/// Inline Simple Lambdas
pub const INLINE_SIMPLE_LAMBDAS: &str = "inline-simple-lambdas";
/// Logging Level
pub const LOG_LEVEL: &str = "log-level";
/// [DEPRECATED] Max time to process method
pub const MAX_PROCESSING_METHOD: &str = "max-time-per-method";
/// Rename Members
pub const RENAME_ENTITIES: &str = "rename-members";
/// User Renamer Class
pub const USER_RENAMER_CLASS: &str = "user-renamer-class";
/// [DEPRECATED] New Line Seperator
pub const NEW_LINE_SEPARATOR: &str = "new-line-separator";
/// Indent String
pub const INDENT_STRING: &str = "indent-string";
/// Preferred line length
pub const PREFERRED_LINE_LENGTH: &str = "preferred-line-length";
/// Banner
pub const BANNER: &str = "banner";
/// Error Message
pub const ERROR_MESSAGE: &str = "error-message";
/// Thread Count
pub const THREADS: &str = "thread-count";
pub const DUMP_ORIGINAL_LINES: &str = "__dump_original_lines__";
pub const UNIT_TEST_MODE: &str = "__unit_test_mode__";
pub const LINE_SEPARATOR_WIN: &str = "\r\n";
pub const LINE_SEPARATOR_UNX: &str = "\n";
/// Low Memory (on by default; `--low-memory=0` keeps all classes in memory)
pub const LOW_MEMORY: &str = "low-memory";
/// Packaged Applications (Spring Boot jars and wars, wars: see `decompiler::packaged_app`; off by
/// default)
pub const PACKAGED_APPS: &str = "packaged-apps";
/// Public Library Lookup (see `decompiler::public_libraries`; off by default: only the library
/// cache is read)
pub const PUBLIC_LIBRARY_LOOKUP: &str = "public-library-lookup";
/// Library Cache (no default: `.rustflower/public-libraries.tsv` in the home directory of the user)
pub const LIBRARY_CACHE: &str = "library-cache";
/// Skip Extra Files
pub const SKIP_EXTRA_FILES: &str = "skip-extra-files";
/// Warn about inconsistent inner attributes
pub const WARN_INCONSISTENT_INNER_CLASSES: &str = "warn-inconsistent-inner-attributes";
/// Dump Bytecode On Error
pub const DUMP_BYTECODE_ON_ERROR: &str = "dump-bytecode-on-error";
/// Dump Exceptions On Error
pub const DUMP_EXCEPTION_ON_ERROR: &str = "dump-exception-on-error";
/// Let a source consumer handle class-level failures while preserving method-level comments.
pub(crate) const PROPAGATE_CLASS_ERRORS: &str = "propagate-class-errors";
/// Decompiler Comments
pub const DECOMPILER_COMMENTS: &str = "decompiler-comments";
/// SourceFile comments
pub const SOURCE_FILE_COMMENTS: &str = "sourcefile-comments";
/// Decompile complex constant-dynamic expressions
pub const DECOMPILE_COMPLEX_CONDYS: &str = "decompile-complex-constant-dynamic";
/// Force JSR inline
pub const FORCE_JSR_INLINE: &str = "force-jsr-inline";
/// Dump Text Tokens
pub const DUMP_TEXT_TOKENS: &str = "dump-text-tokens";
/// Remove Imports
pub const REMOVE_IMPORTS: &str = "remove-imports";
/// Mark Corresponding Synthetics
pub const MARK_CORRESPONDING_SYNTHETICS: &str = "mark-corresponding-synthetics";
/// Excluded Classes
pub const EXCLUDED_CLASSES: &str = "excluded-classes";
/// Included Classes
pub const INCLUDED_CLASSES: &str = "included-classes";
/// Validate inner classes names
pub const VALIDATE_INNER_CLASSES_NAMES: &str = "validate-inner-classes-names";
/// Prettify Ifs
pub const PRETTIFY_IFS: &str = "prettify-ifs";
/// Method to decompile
pub const METHOD_TO_DECOMPILE: &str = "method-to-decompile";

/// Option value type (`DecompilerOption.Type`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OptionType {
  Boolean,
  Integer,
  String,
}

/// Metadata of a documented option.
#[derive(Debug, Clone)]
pub struct OptionInfo {
  pub key: &'static str,
  pub name: &'static str,
  pub description: &'static str,
  pub short_name: Option<&'static str>,
  pub type_: Option<OptionType>,
  pub dynamic_default: Option<&'static str>,
}

/// All options carrying a `@Name` annotation, in declaration order.
pub fn all_options() -> Vec<OptionInfo> {
  vec![
    OptionInfo {
      key: REMOVE_BRIDGE,
      name: "Remove Bridge Methods",
      description: "Removes any methods that are marked as bridge from the decompiled output.",
      short_name: Some("rbr"),
      type_: Some(OptionType::Boolean),
      dynamic_default: None,
    },
    OptionInfo {
      key: REMOVE_SYNTHETIC,
      name: "Remove Synthetic Methods And Fields",
      description: "Removes any methods and fields that are marked as synthetic from the decompiled output.",
      short_name: Some("rsy"),
      type_: Some(OptionType::Boolean),
      dynamic_default: None,
    },
    OptionInfo {
      key: DECOMPILE_INNER,
      name: "Decompile Inner Classes",
      description: "Process inner classes and add them to the decompiled output.",
      short_name: Some("din"),
      type_: Some(OptionType::Boolean),
      dynamic_default: None,
    },
    OptionInfo {
      key: DECOMPILE_CLASS_1_4,
      name: "Decompile Java 4 class references",
      description: "Resugar the Java 1-4 class reference format instead of leaving the synthetic code.",
      short_name: Some("dc4"),
      type_: Some(OptionType::Boolean),
      dynamic_default: None,
    },
    OptionInfo {
      key: DECOMPILE_ASSERTIONS,
      name: "Decompile Assertions",
      description: "Decompile assert statements.",
      short_name: Some("das"),
      type_: Some(OptionType::Boolean),
      dynamic_default: None,
    },
    OptionInfo {
      key: HIDE_EMPTY_SUPER,
      name: "Hide Empty super()",
      description: "Hide super() calls with no parameters.",
      short_name: Some("hes"),
      type_: Some(OptionType::Boolean),
      dynamic_default: None,
    },
    OptionInfo {
      key: HIDE_DEFAULT_CONSTRUCTOR,
      name: "Hide Default Constructor",
      description: "Hide constructors with no parameters and no code.",
      short_name: Some("hdc"),
      type_: Some(OptionType::Boolean),
      dynamic_default: None,
    },
    OptionInfo {
      key: DECOMPILE_GENERIC_SIGNATURES,
      name: "Decompile Generics",
      description: "Decompile generics in classes, methods, fields, and variables.",
      short_name: Some("dgs"),
      type_: Some(OptionType::Boolean),
      dynamic_default: None,
    },
    OptionInfo {
      key: INCORPORATE_RETURNS,
      name: "Incorporate returns in try-catch blocks",
      description: "Integrate returns better in try-catch blocks instead of storing them in a temporary variable.",
      short_name: Some("ner"),
      type_: Some(OptionType::Boolean),
      dynamic_default: None,
    },
    OptionInfo {
      key: ENSURE_SYNCHRONIZED_MONITOR,
      name: "Ensure synchronized ranges are complete",
      description: "If a synchronized block has a monitorenter without any corresponding monitorexit, try to deduce where one should be to ensure the synchronized is correctly decompiled.",
      short_name: Some("esm"),
      type_: Some(OptionType::Boolean),
      dynamic_default: None,
    },
    OptionInfo {
      key: DECOMPILE_ENUM,
      name: "Decompile Enums",
      description: "Decompile enums.",
      short_name: Some("den"),
      type_: Some(OptionType::Boolean),
      dynamic_default: None,
    },
    OptionInfo {
      key: DECOMPILE_PREVIEW,
      name: "Decompile Preview Features",
      description: "Decompile features marked as preview or incubating in the latest Java versions.",
      short_name: Some("dpr"),
      type_: Some(OptionType::Boolean),
      dynamic_default: None,
    },
    OptionInfo {
      key: REMOVE_GET_CLASS_NEW,
      name: "Remove reference getClass()",
      description: "Remove synthetic getClass() calls created by code such as 'obj.new Inner()'.",
      short_name: Some("rgn"),
      type_: Some(OptionType::Boolean),
      dynamic_default: None,
    },
    OptionInfo {
      key: LITERALS_AS_IS,
      name: "Keep Literals As Is",
      description: "Keep NaN, infinities, and pi values as is without resugaring them.",
      short_name: Some("lit"),
      type_: Some(OptionType::Boolean),
      dynamic_default: None,
    },
    OptionInfo {
      key: BOOLEAN_TRUE_ONE,
      name: "Represent boolean as 0/1",
      description: "Represent integers 0 and 1 as booleans.",
      short_name: Some("bto"),
      type_: Some(OptionType::Boolean),
      dynamic_default: None,
    },
    OptionInfo {
      key: ASCII_STRING_CHARACTERS,
      name: "ASCII String Characters",
      description: "Encode non-ASCII characters in string and character literals as Unicode escapes.",
      short_name: Some("asc"),
      type_: Some(OptionType::Boolean),
      dynamic_default: None,
    },
    OptionInfo {
      key: SYNTHETIC_NOT_SET,
      name: "Synthetic Not Set",
      description: "Treat some known structures as synthetic even when not explicitly set.",
      short_name: Some("nns"),
      type_: Some(OptionType::Boolean),
      dynamic_default: None,
    },
    OptionInfo {
      key: UNDEFINED_PARAM_TYPE_OBJECT,
      name: "Treat Undefined Param Type As Object",
      description: "Treat nameless types as java.lang.Object.",
      short_name: Some("uto"),
      type_: Some(OptionType::Boolean),
      dynamic_default: None,
    },
    OptionInfo {
      key: USE_DEBUG_VAR_NAMES,
      name: "Use LVT Names",
      description: "Use LVT names for local variables and parameters instead of var<index>_<version>.",
      short_name: Some("udv"),
      type_: Some(OptionType::Boolean),
      dynamic_default: None,
    },
    OptionInfo {
      key: USE_METHOD_PARAMETERS,
      name: "Use Method Parameters",
      description: "Use method parameter names, as given in the MethodParameters attribute.",
      short_name: Some("ump"),
      type_: Some(OptionType::Boolean),
      dynamic_default: None,
    },
    OptionInfo {
      key: REMOVE_EMPTY_RANGES,
      name: "Remove Empty try-catch blocks",
      description: "Remove try-catch blocks with no code.",
      short_name: Some("rer"),
      type_: Some(OptionType::Boolean),
      dynamic_default: None,
    },
    OptionInfo {
      key: FINALLY_DEINLINE,
      name: "Decompile Finally",
      description: "Decompile finally blocks.",
      short_name: Some("fdi"),
      type_: Some(OptionType::Boolean),
      dynamic_default: None,
    },
    OptionInfo {
      key: LAMBDA_TO_ANONYMOUS_CLASS,
      name: "Decompile Lambdas as Anonymous Classes",
      description: "Decompile lambda expressions as anonymous classes.",
      short_name: Some("lac"),
      type_: Some(OptionType::Boolean),
      dynamic_default: None,
    },
    OptionInfo {
      key: BYTECODE_SOURCE_MAPPING,
      name: "Bytecode to Source Mapping",
      description: "Map Bytecode to source lines.",
      short_name: Some("bsm"),
      type_: Some(OptionType::Boolean),
      dynamic_default: None,
    },
    OptionInfo {
      key: DUMP_CODE_LINES,
      name: "Dump Code Lines",
      description: "Dump line mappings to output archive zip entry extra data.",
      short_name: Some("dcl"),
      type_: Some(OptionType::Boolean),
      dynamic_default: None,
    },
    OptionInfo {
      key: IGNORE_INVALID_BYTECODE,
      name: "Ignore Invalid Bytecode",
      description: "Ignore bytecode that is malformed.",
      short_name: Some("iib"),
      type_: Some(OptionType::Boolean),
      dynamic_default: None,
    },
    OptionInfo {
      key: VERIFY_ANONYMOUS_CLASSES,
      name: "Verify Anonymous Classes",
      description: "Verify that anonymous classes are local.",
      short_name: Some("vac"),
      type_: Some(OptionType::Boolean),
      dynamic_default: None,
    },
    OptionInfo {
      key: TERNARY_CONSTANT_SIMPLIFICATION,
      name: "Ternary Constant Simplification",
      description: "Fold branches of ternary expressions that have boolean true and false constants.",
      short_name: Some("tcs"),
      type_: Some(OptionType::Boolean),
      dynamic_default: None,
    },
    OptionInfo {
      key: PATTERN_MATCHING,
      name: "Pattern Matching",
      description: "Decompile with if and switch pattern matching enabled.",
      short_name: Some("pam"),
      type_: Some(OptionType::Boolean),
      dynamic_default: None,
    },
    OptionInfo {
      key: TRY_LOOP_FIX,
      name: "Try-Loop fix",
      description: "Fixes rare cases of malformed decompilation when try blocks are found inside of while loops",
      short_name: Some("tlf"),
      type_: Some(OptionType::Boolean),
      dynamic_default: None,
    },
    OptionInfo {
      key: TERNARY_CONDITIONS,
      name: "[Experimental] Ternary In If Conditions",
      description: "Tries to collapse if statements that have a ternary in their condition.",
      short_name: Some("tco"),
      type_: Some(OptionType::Boolean),
      dynamic_default: None,
    },
    OptionInfo {
      key: SWITCH_EXPRESSIONS,
      name: "Decompile Switch Expressions",
      description: "Decompile switch expressions in modern Java class files.",
      short_name: Some("swe"),
      type_: Some(OptionType::Boolean),
      dynamic_default: None,
    },
    OptionInfo {
      key: SHOW_HIDDEN_STATEMENTS,
      name: "[Debug] Show hidden statements",
      description: "Display hidden code blocks for debugging purposes.",
      short_name: Some("shs"),
      type_: Some(OptionType::Boolean),
      dynamic_default: None,
    },
    OptionInfo {
      key: OVERRIDE_ANNOTATION,
      name: "Override Annotation",
      description: "Display override annotations for methods known to the decompiler.",
      short_name: Some("ovr"),
      type_: Some(OptionType::Boolean),
      dynamic_default: None,
    },
    OptionInfo {
      key: SIMPLIFY_STACK_SECOND_PASS,
      name: "Second-Pass Stack Simplification",
      description: "Simplify variables across stack bounds to resugar complex statements.",
      short_name: Some("ssp"),
      type_: Some(OptionType::Boolean),
      dynamic_default: None,
    },
    OptionInfo {
      key: VERIFY_VARIABLE_MERGES,
      name: "[Experimental] Verify Variable Merges",
      description: "Tries harder to verify the validity of variable merges. If there are strange variable recompilation issues, this is a good place to start.",
      short_name: Some("vvm"),
      type_: Some(OptionType::Boolean),
      dynamic_default: None,
    },
    OptionInfo {
      key: VERIFY_PRE_POST_VARIABLE_MERGES,
      name: "[Experimental] Verify Pre Post Variable Merges",
      description: "Will try to validate that code before and after variable merges is equivalent",
      short_name: Some("pvm"),
      type_: Some(OptionType::Boolean),
      dynamic_default: None,
    },
    OptionInfo {
      key: OLD_TRY_DEDUP,
      name: "[Experimental] Use old try deduplication",
      description: "Use the old try deduplication algorithm for methods with obfuscated exceptions, which inserts dummy exception handlers instead of duplicating blocks",
      short_name: None,
      type_: Some(OptionType::Boolean),
      dynamic_default: None,
    },
    OptionInfo {
      key: INCLUDE_ENTIRE_CLASSPATH,
      name: "Include Entire Classpath",
      description: "Give the decompiler information about every jar on the classpath.",
      short_name: Some("iec"),
      type_: Some(OptionType::Boolean),
      dynamic_default: None,
    },
    OptionInfo {
      key: INCLUDE_JAVA_RUNTIME,
      name: "Include Java Runtime",
      description: "Give the decompiler information about the Java runtime, either 1 or current for the runtime built into the decompiler, or a path to another runtime (a JDK whose jmods are read)",
      short_name: Some("jrt"),
      type_: Some(OptionType::String),
      dynamic_default: None,
    },
    OptionInfo {
      key: EXPLICIT_GENERIC_ARGUMENTS,
      name: "Explicit Generic Arguments",
      description: "Put explicit diamond generic arguments on method calls.",
      short_name: Some("ega"),
      type_: Some(OptionType::Boolean),
      dynamic_default: None,
    },
    OptionInfo {
      key: INLINE_SIMPLE_LAMBDAS,
      name: "Inline Simple Lambdas",
      description: "Remove braces on simple, one line, lambda expressions.",
      short_name: Some("isl"),
      type_: Some(OptionType::Boolean),
      dynamic_default: None,
    },
    OptionInfo {
      key: LOG_LEVEL,
      name: "Logging Level",
      description: "Logging level. Must be one of: 'info', 'debug', 'warn', 'error'.",
      short_name: Some("log"),
      type_: Some(OptionType::String),
      dynamic_default: None,
    },
    OptionInfo {
      key: MAX_PROCESSING_METHOD,
      name: "[DEPRECATED] Max time to process method",
      description: "Maximum time in seconds to process a method. This is deprecated, do not use.",
      short_name: Some("mpm"),
      type_: Some(OptionType::Integer),
      dynamic_default: None,
    },
    OptionInfo {
      key: RENAME_ENTITIES,
      name: "Rename Members",
      description: "Rename classes, fields, and methods with a number suffix to help in deobfuscation.",
      short_name: Some("ren"),
      type_: Some(OptionType::Boolean),
      dynamic_default: None,
    },
    OptionInfo {
      key: USER_RENAMER_CLASS,
      name: "User Renamer Class",
      description: "Path to a class that implements IIdentifierRenamer.",
      short_name: Some("urc"),
      type_: Some(OptionType::String),
      dynamic_default: None,
    },
    OptionInfo {
      key: NEW_LINE_SEPARATOR,
      name: "[DEPRECATED] New Line Seperator",
      description: "Use \\n instead of \\r\\n for new lines. Deprecated, do not use.",
      short_name: Some("nls"),
      type_: Some(OptionType::Boolean),
      dynamic_default: Some("Disabled on Windows, enabled on other systems"),
    },
    OptionInfo {
      key: INDENT_STRING,
      name: "Indent String",
      description: "A string of spaces or tabs that is placed for each indent level.",
      short_name: Some("ind"),
      type_: Some(OptionType::String),
      dynamic_default: None,
    },
    OptionInfo {
      key: PREFERRED_LINE_LENGTH,
      name: "Preferred line length",
      description: "Max line length before formatting is applied.",
      short_name: Some("pll"),
      type_: Some(OptionType::Integer),
      dynamic_default: None,
    },
    OptionInfo {
      key: BANNER,
      name: "Banner",
      description: "A message to display at the top of the decompiled file.",
      short_name: Some("ban"),
      type_: Some(OptionType::String),
      dynamic_default: None,
    },
    OptionInfo {
      key: ERROR_MESSAGE,
      name: "Error Message",
      description: "Message to display when an error occurs in the decompiler.",
      short_name: Some("erm"),
      type_: Some(OptionType::String),
      dynamic_default: None,
    },
    OptionInfo {
      key: THREADS,
      name: "Thread Count",
      description: "How many threads to use to decompile.",
      short_name: Some("thr"),
      type_: Some(OptionType::Integer),
      dynamic_default: Some("all available processors"),
    },
    OptionInfo {
      key: LOW_MEMORY,
      name: "Low Memory",
      description: "Do not keep all classes in memory: every batch of classes is read again when it is decompiled, of the classes of other batches only the outlines of super types are kept (much less memory; calls into other batches can get extra casts and varargs arrays). Set to false to keep all classes.",
      short_name: Some("lmm"),
      type_: Some(OptionType::Boolean),
      dynamic_default: None,
    },
    OptionInfo {
      key: PACKAGED_APPS,
      name: "Packaged Applications",
      description: "Decompile a Spring Boot executable jar or war, or a war, also unpacked into a directory (at any depth), as an application: its classes and its dependency jars that are not public libraries (known from the library cache, or looked up over the network with --public-library-lookup), each where it is in the archive (a dependency into a directory named like the jar). Public libraries only serve as libraries. For a single source saved into a directory or an archive.",
      short_name: Some("pka"),
      type_: Some(OptionType::Boolean),
      dynamic_default: None,
    },
    OptionInfo {
      key: PUBLIC_LIBRARY_LOOKUP,
      name: "Public Library Lookup",
      description: "Look up the SHA-1 of the dependency jars of a packaged application (see --packaged-apps) in public Maven repositories (deps.dev, Maven Central, JBoss, Spring, Jenkins, Gradle, OSGeo, Eclipse, WSO2, JFrog) to tell public libraries from the application's own jars (the answers are added to the library cache). Without it only the library cache is read. Jars that are not in the library cache and are not or cannot be looked up are decompiled.",
      short_name: Some("plu"),
      type_: Some(OptionType::Boolean),
      dynamic_default: None,
    },
    OptionInfo {
      key: LIBRARY_CACHE,
      name: "Library Cache",
      description: "The file that keeps the answers of the public library lookups (every answer of every repository: a repository is not asked again about a jar it answered for).",
      short_name: Some("lca"),
      type_: Some(OptionType::String),
      dynamic_default: Some("~/.rustflower/public-libraries.tsv or the existing legacy cache"),
    },
    OptionInfo {
      key: SKIP_EXTRA_FILES,
      name: "Skip Extra Files",
      description: "Skip copying non-class files from the input folder or file to the output",
      short_name: Some("sef"),
      type_: Some(OptionType::Boolean),
      dynamic_default: None,
    },
    OptionInfo {
      key: WARN_INCONSISTENT_INNER_CLASSES,
      name: "Warn about inconsistent inner attributes",
      description: "Warn about inconsistent inner class attributes",
      short_name: Some("win"),
      type_: Some(OptionType::Boolean),
      dynamic_default: None,
    },
    OptionInfo {
      key: DUMP_BYTECODE_ON_ERROR,
      name: "Dump Bytecode On Error",
      description: "Put the bytecode in the method body when an error occurs.",
      short_name: Some("dbe"),
      type_: Some(OptionType::Boolean),
      dynamic_default: None,
    },
    OptionInfo {
      key: DUMP_EXCEPTION_ON_ERROR,
      name: "Dump Exceptions On Error",
      description: "Show the error in a comment when decompilation fails. The first line gives the reason.",
      short_name: Some("dee"),
      type_: Some(OptionType::Boolean),
      dynamic_default: None,
    },
    OptionInfo {
      key: DECOMPILER_COMMENTS,
      name: "Decompiler Comments",
      description: "Sometimes, odd behavior of the bytecode or unfixable problems occur. This enables or disables the adding of those to the decompiled output.",
      short_name: Some("dec"),
      type_: Some(OptionType::Boolean),
      dynamic_default: None,
    },
    OptionInfo {
      key: SOURCE_FILE_COMMENTS,
      name: "SourceFile comments",
      description: "Add debug comments showing the class SourceFile attribute if present.",
      short_name: Some("sfc"),
      type_: Some(OptionType::Boolean),
      dynamic_default: None,
    },
    OptionInfo {
      key: DECOMPILE_COMPLEX_CONDYS,
      name: "Decompile complex constant-dynamic expressions",
      description: "Some constant-dynamic expressions can't be converted to a single Java expression with identical run-time behaviour. This decompiles them to a similar non-lazy expression, marked with a comment.",
      short_name: Some("dcc"),
      type_: Some(OptionType::Boolean),
      dynamic_default: None,
    },
    OptionInfo {
      key: FORCE_JSR_INLINE,
      name: "Force JSR inline",
      description: "Forces the processing of JSR instructions even if the class files shouldn't contain it (Java 7+)",
      short_name: Some("fji"),
      type_: Some(OptionType::Boolean),
      dynamic_default: None,
    },
    OptionInfo {
      key: DUMP_TEXT_TOKENS,
      name: "Dump Text Tokens",
      description: "Dump Text Tokens on each class file",
      short_name: Some("dtt"),
      type_: Some(OptionType::Boolean),
      dynamic_default: None,
    },
    OptionInfo {
      key: REMOVE_IMPORTS,
      name: "Remove Imports",
      description: "Remove import statements from the decompiled code",
      short_name: Some("rim"),
      type_: Some(OptionType::Boolean),
      dynamic_default: None,
    },
    OptionInfo {
      key: MARK_CORRESPONDING_SYNTHETICS,
      name: "Mark Corresponding Synthetics",
      description: "Mark lambdas and anonymous and local classes with their respective synthetic constructs",
      short_name: Some("mcs"),
      type_: None,
      dynamic_default: None,
    },
    OptionInfo {
      key: EXCLUDED_CLASSES,
      name: "Excluded Classes",
      description: "Exclude classes from decompilation if their fully qualified names match the specified regular expression.",
      short_name: None,
      type_: Some(OptionType::String),
      dynamic_default: None,
    },
    OptionInfo {
      key: INCLUDED_CLASSES,
      name: "Included Classes",
      description: "Include classes in decompilation only if their fully qualified names match the specified regular expression.",
      short_name: None,
      type_: Some(OptionType::String),
      dynamic_default: None,
    },
    OptionInfo {
      key: VALIDATE_INNER_CLASSES_NAMES,
      name: "Validate inner classes names",
      description: "Validates that the inner class name is correct (if it is separated using \"$\" for example BaseClass$InnerClass). If not then inner class won't be processed.",
      short_name: None,
      type_: Some(OptionType::Boolean),
      dynamic_default: None,
    },
    OptionInfo {
      key: PRETTIFY_IFS,
      name: "Prettify Ifs",
      description: "Use heuristics to restructure if statements to make them clearer to read.",
      short_name: None,
      type_: Some(OptionType::Boolean),
      dynamic_default: None,
    },
    OptionInfo {
      key: METHOD_TO_DECOMPILE,
      name: "Method to decompile",
      description: "Select methods to render. Use owner + \".\" + name + descriptor, for example foo/Bar.baz()V, or name + descriptor for a method in the root class. Separate multiple selectors with newlines.",
      short_name: None,
      type_: Some(OptionType::String),
      dynamic_default: None,
    },
  ]
}

/// `IFernflowerPreferences.getDefaults()`
pub fn defaults() -> HashMap<String, String> {
  let mut d = HashMap::new();
  d.insert(REMOVE_BRIDGE.to_string(), "1".to_string());
  d.insert(REMOVE_SYNTHETIC.to_string(), "1".to_string());
  d.insert(DECOMPILE_INNER.to_string(), "1".to_string());
  d.insert(DECOMPILE_CLASS_1_4.to_string(), "1".to_string());
  d.insert(DECOMPILE_ASSERTIONS.to_string(), "1".to_string());
  d.insert(HIDE_EMPTY_SUPER.to_string(), "1".to_string());
  d.insert(HIDE_DEFAULT_CONSTRUCTOR.to_string(), "1".to_string());
  d.insert(DECOMPILE_GENERIC_SIGNATURES.to_string(), "1".to_string());
  d.insert(INCORPORATE_RETURNS.to_string(), "1".to_string());
  d.insert(ENSURE_SYNCHRONIZED_MONITOR.to_string(), "1".to_string());
  d.insert(DECOMPILE_ENUM.to_string(), "1".to_string());
  d.insert(REMOVE_GET_CLASS_NEW.to_string(), "1".to_string());
  d.insert(LITERALS_AS_IS.to_string(), "0".to_string());
  d.insert(BOOLEAN_TRUE_ONE.to_string(), "1".to_string());
  d.insert(ASCII_STRING_CHARACTERS.to_string(), "0".to_string());
  d.insert(SYNTHETIC_NOT_SET.to_string(), "0".to_string());
  d.insert(UNDEFINED_PARAM_TYPE_OBJECT.to_string(), "1".to_string());
  d.insert(USE_DEBUG_VAR_NAMES.to_string(), "1".to_string());
  d.insert(USE_METHOD_PARAMETERS.to_string(), "1".to_string());
  d.insert(REMOVE_EMPTY_RANGES.to_string(), "1".to_string());
  d.insert(FINALLY_DEINLINE.to_string(), "1".to_string());
  d.insert(LAMBDA_TO_ANONYMOUS_CLASS.to_string(), "0".to_string());
  d.insert(BYTECODE_SOURCE_MAPPING.to_string(), "0".to_string());
  d.insert(DUMP_CODE_LINES.to_string(), "0".to_string());
  d.insert(IGNORE_INVALID_BYTECODE.to_string(), "0".to_string());
  d.insert(VERIFY_ANONYMOUS_CLASSES.to_string(), "0".to_string());
  d.insert(TERNARY_CONSTANT_SIMPLIFICATION.to_string(), "0".to_string());
  d.insert(OVERRIDE_ANNOTATION.to_string(), "1".to_string());
  d.insert(PATTERN_MATCHING.to_string(), "1".to_string());
  d.insert(TRY_LOOP_FIX.to_string(), "1".to_string());
  d.insert(TERNARY_CONDITIONS.to_string(), "1".to_string());
  d.insert(SWITCH_EXPRESSIONS.to_string(), "1".to_string());
  d.insert(SHOW_HIDDEN_STATEMENTS.to_string(), "0".to_string());
  d.insert(SIMPLIFY_STACK_SECOND_PASS.to_string(), "1".to_string());
  d.insert(VERIFY_VARIABLE_MERGES.to_string(), "0".to_string());
  d.insert(VERIFY_PRE_POST_VARIABLE_MERGES.to_string(), "0".to_string());
  d.insert(OLD_TRY_DEDUP.to_string(), "0".to_string());
  d.insert(DECOMPILE_PREVIEW.to_string(), "1".to_string());
  d.insert(INCLUDE_ENTIRE_CLASSPATH.to_string(), "0".to_string());
  d.insert(INCLUDE_JAVA_RUNTIME.to_string(), "1".to_string());
  d.insert(EXPLICIT_GENERIC_ARGUMENTS.to_string(), "0".to_string());
  d.insert(INLINE_SIMPLE_LAMBDAS.to_string(), "1".to_string());
  d.insert(LOG_LEVEL.to_string(), "INFO".to_string());
  d.insert(MAX_PROCESSING_METHOD.to_string(), "0".to_string());
  d.insert(RENAME_ENTITIES.to_string(), "0".to_string());
  d.insert(NEW_LINE_SEPARATOR.to_string(), "1".to_string());
  d.insert(INDENT_STRING.to_string(), "   ".to_string());
  d.insert(PREFERRED_LINE_LENGTH.to_string(), "160".to_string());
  d.insert(BANNER.to_string(), "".to_string());
  d.insert(ERROR_MESSAGE.to_string(), "When reporting this issue, include the RustFlower version and the failure details.".to_string());
  d.insert(UNIT_TEST_MODE.to_string(), "0".to_string());
  d.insert(DUMP_ORIGINAL_LINES.to_string(), "0".to_string());
  d.insert(THREADS.to_string(), std::thread::available_parallelism().map(|n| n.get()).unwrap_or(1).to_string());
  d.insert(LOW_MEMORY.to_string(), "1".to_string());
  d.insert(PACKAGED_APPS.to_string(), "0".to_string());
  d.insert(PUBLIC_LIBRARY_LOOKUP.to_string(), "0".to_string());
  d.insert(SKIP_EXTRA_FILES.to_string(), "0".to_string());
  d.insert(WARN_INCONSISTENT_INNER_CLASSES.to_string(), "1".to_string());
  d.insert(DUMP_BYTECODE_ON_ERROR.to_string(), "1".to_string());
  d.insert(DUMP_EXCEPTION_ON_ERROR.to_string(), "1".to_string());
  d.insert(DECOMPILER_COMMENTS.to_string(), "1".to_string());
  d.insert(SOURCE_FILE_COMMENTS.to_string(), "0".to_string());
  d.insert(DECOMPILE_COMPLEX_CONDYS.to_string(), "0".to_string());
  d.insert(FORCE_JSR_INLINE.to_string(), "0".to_string());
  d.insert(DUMP_TEXT_TOKENS.to_string(), "0".to_string());
  d.insert(REMOVE_IMPORTS.to_string(), "0".to_string());
  d.insert(MARK_CORRESPONDING_SYNTHETICS.to_string(), "0".to_string());
  d.insert(EXCLUDED_CLASSES.to_string(), "".to_string());
  d.insert(INCLUDED_CLASSES.to_string(), "".to_string());
  d.insert(VALIDATE_INNER_CLASSES_NAMES.to_string(), "1".to_string());
  d.insert(PRETTIFY_IFS.to_string(), "1".to_string());
  d.insert(METHOD_TO_DECOMPILE.to_string(), "".to_string());
  d
}
