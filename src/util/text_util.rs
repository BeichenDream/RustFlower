//! Port of `TextUtil`.

use crate::util::java_chars;
use crate::util::java_chars::JavaUnits;

const KEYWORDS: &[&str] = &[
  "abstract", "default", "if", "private", "this", "boolean", "do", "implements", "protected", "throw", "break", "double", "import",
  "public", "throws", "byte", "else", "instanceof", "return", "transient", "case", "extends", "int", "short", "try", "catch", "final",
  "interface", "static", "void", "char", "finally", "long", "strictfp", "volatile", "class", "float", "native", "super", "while",
  "const", "for", "new", "switch", "continue", "goto", "package", "synchronized", "true", "false", "null", "assert",
];

/// Indent string repeated `length` times, using the configured indent.
pub fn get_indent_string(length: i32) -> String {
  if length <= 0 {
    return String::new();
  }
  let indent = crate::util::text_buffer::text_settings().indent;
  indent.repeat(length as usize)
}

pub fn is_printable_unicode(c: u16) -> bool {
  java_chars::is_printable_unicode(c)
}

/// `\\uXXXX` literal of a UTF-16 unit.
pub fn char_to_unicode_literal(value: i32) -> String {
  format!("\\u{:04x}", value as u32 & 0xFFFF)
}

/// `isValidIdentifier(id, version, mt)`; `has_enums` is `version.hasEnums()` and
/// `method_is_static` is whether the method has `ACC_STATIC`.
pub fn is_valid_identifier(id: &str, has_enums: bool, method_is_static: bool) -> bool {
  is_java_identifier(id) && !is_keyword(id, has_enums, method_is_static)
}

fn is_java_identifier(id: &str) -> bool {
  let mut units = id.java_units();
  match units.next() {
    None => return false,
    Some(first) => {
      if !java_chars::is_java_identifier_start(first) {
        return false;
      }
    }
  }
  units.all(java_chars::is_java_identifier_part)
}

pub fn is_keyword(id: &str, has_enums: bool, method_is_static: bool) -> bool {
  KEYWORDS.contains(&id) || (has_enums && id == "enum") || (method_is_static && id == "this")
}

/// Plain keyword check, without version / method context.
pub fn is_plain_keyword(id: &str) -> bool {
  KEYWORDS.contains(&id)
}

pub fn get_instruction_name(opcode: i32) -> &'static str {
  if opcode < 0 {
    return "<invalid>";
  }
  OPCODE_NAMES.get(opcode as usize).copied().unwrap_or("<invalid>")
}

const OPCODE_NAMES: &[&str] = &[
  "nop", "aconst_null", "iconst_m1", "iconst_0", "iconst_1", "iconst_2", "iconst_3", "iconst_4", "iconst_5", "lconst_0", "lconst_1",
  "fconst_0", "fconst_1", "fconst_2", "dconst_0", "dconst_1", "bipush", "sipush", "ldc", "ldc_w", "ldc2_w", "iload", "lload", "fload",
  "dload", "aload", "iload_0", "iload_1", "iload_2", "iload_3", "lload_0", "lload_1", "lload_2", "lload_3", "fload_0", "fload_1",
  "fload_2", "fload_3", "dload_0", "dload_1", "dload_2", "dload_3", "aload_0", "aload_1", "aload_2", "aload_3", "iaload", "laload",
  "faload", "daload", "aaload", "baload", "caload", "saload", "istore", "lstore", "fstore", "dstore", "astore", "istore_0", "istore_1",
  "istore_2", "istore_3", "lstore_0", "lstore_1", "lstore_2", "lstore_3", "fstore_0", "fstore_1", "fstore_2", "fstore_3", "dstore_0",
  "dstore_1", "dstore_2", "dstore_3", "astore_0", "astore_1", "astore_2", "astore_3", "iastore", "lastore", "fastore", "dastore",
  "aastore", "bastore", "castore", "sastore", "pop", "pop2", "dup", "dup_x1", "dup_x2", "dup2", "dup2_x1", "dup2_x2", "swap", "iadd",
  "ladd", "fadd", "dadd", "isub", "lsub", "fsub", "dsub", "imul", "lmul", "fmul", "dmul", "idiv", "ldiv", "fdiv", "ddiv", "irem", "lrem",
  "frem", "drem", "ineg", "lneg", "fneg", "dneg", "ishl", "lshl", "ishr", "lshr", "iushr", "lushr", "iand", "land", "ior", "lor", "ixor",
  "lxor", "iinc", "i2l", "i2f", "i2d", "l2i", "l2f", "l2d", "f2i", "f2l", "f2d", "d2i", "d2l", "d2f", "i2b", "i2c", "i2s", "lcmp",
  "fcmpl", "fcmpg", "dcmpl", "dcmpg", "ifeq", "ifne", "iflt", "ifge", "ifgt", "ifle", "if_icmpeq", "if_icmpne", "if_icmplt",
  "if_icmpge", "if_icmpgt", "if_icmple", "if_acmpeq", "if_acmpne", "goto", "jsr", "ret", "tableswitch", "lookupswitch", "ireturn",
  "lreturn", "freturn", "dreturn", "areturn", "return", "getstatic", "putstatic", "getfield", "putfield", "invokevirtual",
  "invokespecial", "invokestatic", "invokeinterface", "invokedynamic", "new", "newarray", "anewarray", "arraylength", "athrow",
  "checkcast", "instanceof", "monitorenter", "monitorexit", "wide", "multianewarray", "ifnull", "ifnonnull", "goto_w", "jsr_w",
];
