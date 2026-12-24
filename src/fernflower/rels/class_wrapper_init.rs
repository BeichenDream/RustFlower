//! `ClassWrapper.init(spec)`: decompiles all methods of a class.

use std::sync::Arc;
use std::time::{Duration, Instant};

use crate::api::plugin::LanguageSpec;
use crate::code::code_constants::ACC_STATIC;
use crate::code::method_properties::MethodProperties;
use crate::error::{ErrorKind, Result};
use crate::fernflower::cancellation;
use crate::fernflower::class_writer::parse_method_descriptor;
use crate::fernflower::collectors::var_names_collector::VarNamesCollector;
use crate::fernflower::decompiler_context;
use crate::fernflower::extern_::logger::Severity;
use crate::fernflower::extern_::preferences as prefs;
use crate::fernflower::rels::method_processor::code_to_java;
use crate::fernflower::rels::method_wrapper::MethodWrapper;
use crate::ir::ctx::Ctx;
use crate::ir::{MethodId, StatId, WrapperId};
use crate::modules::code::method_properties_processor;
use crate::modules::decompiler::vars::var_definition_helper::set_debug_var_names;
use crate::modules::decompiler::vars::var_processor::VarProcessor;
use crate::modules::decompiler::vars::var_version_pair::VarVersionPair;
use crate::structs::struct_class::StructMethod;
use crate::util::interpreter_util::make_unique_key;

/// `ClassWrapper.init(spec)`
pub fn init(ctx: &mut Ctx, wrapper: WrapperId, spec: Option<&LanguageSpec>) -> Result<()> {
  let class_struct = ctx.wrapper(wrapper)?.class_struct.clone();
  let node = ctx.wrapper(wrapper)?.node;
  ctx.cur.class = Some(class_struct.clone());
  ctx.cur.wrapper = Some(wrapper);
  ctx.cur.node = Some(node);
  let logger = decompiler_context::logger();
  logger.start_class(&class_struct.qualified_name);

  let max_sec = decompiler_context::get_property_str(prefs::MAX_PROCESSING_METHOD).trim().parse::<i64>().unwrap_or(0);
  let test_mode = decompiler_context::get_option(prefs::UNIT_TEST_MODE);

  // Pre-process
  let methods: Vec<Arc<StructMethod>> = class_struct.get_methods().iter().cloned().collect();
  for mt in &methods {
    let mut props = MethodProperties::new(mt.clone());
    method_properties_processor::parse(mt, &class_struct, &mut props);
    ctx.wrapper_mut(wrapper)?.method_properties.insert(make_unique_key(&mt.name, &mt.descriptor), props);
  }

  for mt in &methods {
    logger.start_method_with_descriptor(&mt.name, &mt.descriptor);

    let md = parse_method_descriptor(ctx, mt, None)?;
    let vp = ctx.add_varproc(VarProcessor::new(mt.clone(), md.clone()));
    // DecompilerContext.startMethod(varProc)
    ctx.cur.var_processor = Some(vp);
    ctx.counter = ctx.new_counter();
    let counter = ctx.counter;

    let mut root: Option<StatId> = None;
    let mut error = None;

    let res: Result<()> = (|| {
      if mt.contains_code() {
        if max_sec <= 0 || test_mode {
          root = Some(code_to_java(ctx, &class_struct, mt, &md, vp, spec)?);
        } else {
          cancellation::set_deadline(Some(Instant::now() + Duration::from_secs(max_sec as u64)));
          let r = code_to_java(ctx, &class_struct, mt, &md, vp, spec);
          cancellation::set_deadline(None);
          match r {
            Ok(r) => root = Some(r),
            Err(e) if e.kind == ErrorKind::Timeout => {
              let message = format!("Processing time limit exceeded for method {}, execution interrupted.", mt.name);
              decompiler_context::log(&message, Severity::Error);
              return Err(e);
            }
            Err(e) => return Err(e),
          }
        }
      } else {
        let this_var = !mt.has_modifier(ACC_STATIC);

        let mut param_count = 0;
        if this_var {
          ctx.varproc_mut(vp)?.this_vars.insert(VarVersionPair::new(0, 0), class_struct.qualified_name.clone());
          param_count = 1;
        }
        param_count += md.params.len();

        let mut var_index = 0;
        for i in 0..param_count {
          let p = ctx.varproc_mut(vp)?;
          let name = p.var_names_collector.get_free_name_index(var_index);
          p.set_var_name(VarVersionPair::new(var_index, 0), &name);
          p.mark_param(VarVersionPair::new(var_index, 0));

          if this_var {
            if i == 0 {
              var_index += 1;
            } else {
              var_index += md.params.get(i - 1).map(|t| t.stack_size).unwrap_or(1);
            }
          } else {
            var_index += md.params.get(i).map(|t| t.stack_size).unwrap_or(1);
          }
        }
      }
      Ok(())
    })();

    if let Err(t) = res {
      if t.is_cancelled() {
        return Err(t);
      }
      let message = format!("Method {} {} in class {} couldn't be decompiled.", mt.name, mt.descriptor, class_struct.qualified_name);
      decompiler_context::log_err(&message, Severity::Warn, &t);
      error = Some(t);
    }

    let mut method_wrapper = MethodWrapper::new(root, vp, mt.clone(), class_struct.clone(), counter);
    if let Some(r) = root {
      if let Some(rd) = ctx.s(r)?.as_root() {
        if let Some(lines) = &rd.comment_lines {
          for s in lines {
            method_wrapper.add_comment(s);
          }
        }
        method_wrapper.add_error_comment |= rd.add_error_comment;
      }
    }
    let has_error = error.is_some();
    method_wrapper.decompile_error = error;

    let mid = MethodId(ctx.methods.len() as u32);
    ctx.methods.push(method_wrapper);
    ctx.wrapper_mut(wrapper)?.methods.add_with_key(mid, make_unique_key(&mt.name, &mt.descriptor));

    if !has_error {
      // rename vars so that no one has the same name as a field
      let mut names_collector = VarNamesCollector::new();
      for f in class_struct.get_fields().iter() {
        names_collector.add_name(&f.name);
      }
      ctx.varproc_mut(vp)?.refresh_var_names(&mut names_collector);

      // if debug information present and should be used
      if decompiler_context::get_option(prefs::USE_DEBUG_VAR_NAMES) {
        if let Some(attr) = mt.local_variable_attr() {
          // only param names here
          if let Some(r) = root {
            set_debug_var_names(ctx, vp, r, &attr.get_map_names())?;
          }
        }
      }
    }

    // big classes: free what the method left unreachable (a failure leaves the arena as it is)
    if let Err(e) = ctx.compact_arena_if_grown(wrapper) {
      decompiler_context::log_err(&format!("Could not free the unused code of class {}", class_struct.qualified_name), Severity::Warn, &e);
    }

    logger.end_method();
  }

  logger.end_class();
  Ok(())
}
