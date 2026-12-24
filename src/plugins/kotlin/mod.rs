//! Port of the `kotlin` plugin: detects Kotlin classes by their `@kotlin.Metadata` and decompiles
//! them as Kotlin (`KotlinPlugin` and `KotlinOptions`).

pub mod chooser;
pub mod expr;
pub mod imports;
pub mod kstruct;
pub mod ktypes;
pub mod kutils;
pub mod members;
pub mod metadata;
pub mod objects;
pub mod passes;
pub mod stat;
pub mod writer;

use std::sync::Arc;

use crate::api::plugin::{pass, wrapped_pass, ClassPass, GraphParser, LanguageSpec, LoopingPassBuilder, MainPassBuilder, Pass, Plugin, PluginOptions};
use crate::code::cfg::control_flow_graph::ControlFlowGraph;
use crate::error::{DecompError, Result};
use crate::fernflower::extern_::preferences::{OptionInfo, OptionType};
use crate::fernflower::rels::{nested_class_processor, nested_member_access::NestedMemberAccess};
use crate::ir::ctx::Ctx;
use crate::ir::{NodeId, StatId};
use crate::modules::code::{dead_code_helper, exception_deobfuscator};
use crate::modules::decompiler::decompose::dom_helper;
use crate::modules::decompiler::expr_processor::ExprProcessor;
use crate::modules::decompiler::pp_and_mm_helper;
use crate::modules::decompiler::secondary_functions_helper::{self, IdentifySecondaryOptions};
use crate::modules::decompiler::stack_vars_processor::{self, StackSimplifyOptions};
use crate::modules::decompiler::vars::{var_definition_helper, var_versions_processor};
use crate::modules::decompiler::{
  assert_processor, clear_struct_helper, eliminate_loops_helper, exit_helper, if_helper, inline_single_block_helper, label_helper, loop_extract_helper,
  merge_helper, sequence_helper,
};
use crate::structs::struct_class::StructMethod;

/// `KotlinOptions.SHOW_PUBLIC_VISIBILITY`
pub const SHOW_PUBLIC_VISIBILITY: &str = "kt-show-public";
/// `KotlinOptions.DECOMPILE_KOTLIN`
pub const DECOMPILE_KOTLIN: &str = "kt-enable";
/// `KotlinOptions.UNKNOWN_DEFAULT_ARG_STRING`
pub const UNKNOWN_DEFAULT_ARG_STRING: &str = "kt-unknown-defaults";
/// `KotlinOptions.COLLAPSE_STRING_CONCATENATION`
pub const COLLAPSE_STRING_CONCATENATION: &str = "kt-collapse-string-concat";
/// `KotlinOptions.ALWAYS_EXPORT_METADATA`
pub const ALWAYS_EXPORT_METADATA: &str = "kt-export-metadata";
/// `KotlinOptions.DECOMPILE_FACADES`
pub const DECOMPILE_FACADES: &str = "kt-decompile-facades";

/// `KotlinPlugin`
pub struct KotlinPlugin;

impl Plugin for KotlinPlugin {
  fn id(&self) -> &str {
    "Kotlin"
  }

  fn description(&self) -> &str {
    "Detects and decompiles Kotlin class files."
  }

  fn get_plugin_options(&self) -> Option<PluginOptions> {
    let option = |key: &'static str, name: &'static str, description: &'static str, t: OptionType| OptionInfo {
      key,
      name,
      description,
      short_name: None,
      type_: Some(t),
      dynamic_default: None,
    };
    Some(PluginOptions {
      defaults: vec![
        (SHOW_PUBLIC_VISIBILITY.to_string(), "1".to_string()),
        (DECOMPILE_KOTLIN.to_string(), "1".to_string()),
        (UNKNOWN_DEFAULT_ARG_STRING.to_string(), "...".to_string()),
        (COLLAPSE_STRING_CONCATENATION.to_string(), "1".to_string()),
        (ALWAYS_EXPORT_METADATA.to_string(), "0".to_string()),
        (DECOMPILE_FACADES.to_string(), "0".to_string()),
      ],
      options: vec![
        option(SHOW_PUBLIC_VISIBILITY, "Show public visibility", "If a construct is public, show the public keyword", OptionType::Boolean),
        option(DECOMPILE_KOTLIN, "Enable Kotlin plugin", "Decompile Kotlin classes as Kotlin instead of Java", OptionType::Boolean),
        option(
          UNKNOWN_DEFAULT_ARG_STRING,
          "Unknown default arg string",
          "String to use for unknown default arguments, or empty to not indicate unknown defaults",
          OptionType::String,
        ),
        option(COLLAPSE_STRING_CONCATENATION, "Collapse string concatenation", "Convert string concatenations to Kotlin string templates.", OptionType::Boolean),
        option(
          ALWAYS_EXPORT_METADATA,
          "Always export metadata",
          "If Kotlin decompilation is disabled, metadata will not be parsed. If enabled, this will always parse Kotlin metadata for use by other plugins.",
          OptionType::Boolean,
        ),
        option(DECOMPILE_FACADES, "Decompile facades", "Decompile multi-file facades into their wrapper-function classes.", OptionType::Boolean),
      ],
    })
  }

  fn get_language_spec(&self) -> Option<LanguageSpec> {
    Some(LanguageSpec {
      name: "kotlin".to_string(),
      chooser: Arc::new(chooser::KotlinChooser),
      graph_parser: Some(Arc::new(DomHelperParser)),
      writer: Arc::new(writer::KotlinWriter),
      pass: make_pass(),
      cfg_pass: make_cfg_pass(),
      root_processor: Some(Arc::new(RootProcessor)),
      extension: "kt".to_string(),
    })
  }
}

/// `new DomHelper()` as the graph parser of the language.
struct DomHelperParser;

impl GraphParser for DomHelperParser {
  fn create_statement(&self, ctx: &mut Ctx, graph: &mut ControlFlowGraph, mt: &Arc<StructMethod>) -> Result<StatId> {
    dom_helper::parse_graph(ctx, graph, mt, 0)
  }
}

/// `getRootProcessor()`
struct RootProcessor;

impl ClassPass for RootProcessor {
  fn run(&self, ctx: &mut Ctx, root: NodeId) -> Result<()> {
    nested_class_processor::process_class(ctx, root, root)?;

    NestedMemberAccess::new().propagate_member_access(ctx, root)?;
    Ok(())
  }
}

fn graph<'a, 'b>(pctx: &'a mut crate::api::plugin::PassContext<'b>) -> Result<&'a mut ControlFlowGraph> {
  pctx.graph.as_deref_mut().ok_or_else(|| DecompError::null("pass context without control flow graph"))
}

/// `makeCfgPass()`
fn make_cfg_pass() -> Arc<dyn Pass> {
  MainPassBuilder::new()
    .add_pass("RemoveCircular", wrapped_pass(|ctx, pctx| exception_deobfuscator::remove_circular_ranges(&mut ctx.arena, graph(pctx)?)))
    .add_pass("RestorePop", wrapped_pass(|ctx, pctx| exception_deobfuscator::restore_pop_ranges(&mut ctx.arena, graph(pctx)?)))
    .add_pass("RemoveEmpty", wrapped_pass(|ctx, pctx| exception_deobfuscator::remove_empty_ranges(&mut ctx.arena, graph(pctx)?)))
    .add_pass("ExtendMonitors", wrapped_pass(|ctx, pctx| dead_code_helper::extend_synchronized_range_to_monitorexit(&mut ctx.arena, graph(pctx)?)))
    .add_pass("ValueReturns", wrapped_pass(|ctx, pctx| dead_code_helper::incorporate_value_returns(&mut ctx.arena, graph(pctx)?)))
    .add_pass("InsertEmpty", wrapped_pass(|ctx, pctx| exception_deobfuscator::insert_empty_exception_handler_blocks(&mut ctx.arena, graph(pctx)?)))
    .add_pass("MergeBlocks", wrapped_pass(|ctx, pctx| dead_code_helper::merge_basic_blocks(&mut ctx.arena, graph(pctx)?)))
    .add_pass("ObfExceptions", Arc::new(passes::ObfuscatedExceptionsPass))
    .build()
}

/// `INLINE_ALL_VARS`
fn inline_all_vars() -> StackSimplifyOptions {
  StackSimplifyOptions { inline_regular_vars: true }
}

/// `FORCE_TERNARY_SIMPLIFY`
fn force_ternary_simplify() -> IdentifySecondaryOptions {
  IdentifySecondaryOptions::default().force_ternary_simplification()
}

/// `makePass()`
fn make_pass() -> Arc<dyn Pass> {
  MainPassBuilder::new()
    .add_pass("Finally", Arc::new(passes::JavaFinallyPass))
    .add_pass("BuildFinallySynchronized", pass(|ctx, pctx| dom_helper::build_synchronized(ctx, pctx.root()?)))
    .add_pass("RemoveSynchronized", pass(|ctx, pctx| dom_helper::remove_synchronized_handler(ctx, pctx.root()?)))
    .add_pass("CondenseSequences", wrapped_pass(|ctx, pctx| sequence_helper::condense_sequences(ctx, pctx.root()?)))
    .add_pass("ClearStatements", wrapped_pass(|ctx, pctx| clear_struct_helper::clear_statements(ctx, pctx.root()?)))
    .add_pass(
      "ProcessExpr",
      wrapped_pass(|ctx, pctx| {
        let md = ctx.arena.add_md(pctx.md.clone());
        ExprProcessor::new(md, pctx.var_proc).process_statement(ctx, pctx.root()?, &pctx.cl)
      }),
    )
    .add_pass("CondenseSequences_1", wrapped_pass(|ctx, pctx| sequence_helper::condense_sequences(ctx, pctx.root()?)))
    .add_pass("StackVars", Arc::new(passes::StackVarInitialPass))
    .add_pass("InlineIfPPMM", pass(|ctx, pctx| pp_and_mm_helper::inline_ppi_and_mmi_if(ctx, pctx.root()?)))
    .add_pass("BuildAsserts", wrapped_pass(|ctx, pctx| assert_processor::build_assertions(ctx, pctx.root()?).map(|_| ())))
    .add_pass(
      "MainLoop",
      LoopingPassBuilder::new("Main")
        .add_fallthrough_pass("ResetEdges", wrapped_pass(|ctx, pctx| label_helper::clean_up_edges(ctx, pctx.root()?)))
        .add_fallthrough_pass(
          "MergeLoop",
          LoopingPassBuilder::new("Merge")
            .add_looping_pass("EliminateLoops", pass(|ctx, pctx| eliminate_loops_helper::eliminate_loops(ctx, pctx.root()?, &pctx.cl)))
            .add_fallthrough_pass("EnhanceLoops", Arc::new(passes::KMergePass))
            .add_looping_pass("ExtractLoops", pass(|ctx, pctx| loop_extract_helper::extract_loops(ctx, pctx.root()?)))
            .add_looping_pass("MergeAllIfs", pass(|ctx, pctx| if_helper::merge_all_ifs(ctx, pctx.root()?)))
            .build(),
        )
        .add_fallthrough_pass("SimplifyStack", wrapped_pass(|ctx, pctx| stack_vars_processor::simplify_stack_vars(ctx, pctx.root()?, &pctx.mt, &pctx.cl)))
        .add_fallthrough_pass("VarVersions", wrapped_pass(|ctx, pctx| var_versions_processor::set_var_versions(ctx, pctx.root()?, pctx.var_proc)))
        .add_fallthrough_pass("IdentifyLabels", wrapped_pass(|ctx, pctx| label_helper::identify_labels(ctx, pctx.root()?)))
        .add_looping_pass(
          "IdentifySecondary",
          pass(|ctx, pctx| secondary_functions_helper::identify_secondary_functions_opts(ctx, pctx.root()?, pctx.var_proc, force_ternary_simplify())),
        )
        .add_fallthrough_pass("EliminateDead", Arc::new(passes::EliminateDeadVarsPass))
        .add_looping_pass("InlineSingleBlocks", pass(|ctx, pctx| inline_single_block_helper::inline_single_blocks(ctx, pctx.root()?)))
        .add_looping_pass("MakeDoWhile", pass(|ctx, pctx| merge_helper::make_do_while_loops(ctx, pctx.root()?)))
        .add_looping_pass("CondenseDo", pass(|ctx, pctx| merge_helper::condense_infinite_loops_with_return(ctx, pctx.root()?)))
        .add_looping_pass("CondenseExits", pass(|ctx, pctx| exit_helper::condense_exits(ctx, pctx.root()?)))
        .build(),
    )
    .add_pass(
      "SimplifyStack",
      wrapped_pass(|ctx, pctx| stack_vars_processor::simplify_stack_vars_with(ctx, pctx.root()?, &pctx.mt, &pctx.cl, inline_all_vars())),
    )
    .add_pass("AdjustReturnType", pass(|ctx, pctx| exit_helper::adjust_return_type(ctx, pctx.root()?, &pctx.md)))
    .add_pass("RedundantReturns", pass(|ctx, pctx| exit_helper::remove_redundant_returns(ctx, pctx.root()?)))
    .add_pass(
      "IdentifySecondary",
      pass(|ctx, pctx| secondary_functions_helper::identify_secondary_functions_opts(ctx, pctx.root()?, pctx.var_proc, force_ternary_simplify())),
    )
    .add_pass("SetVarDefinitions", wrapped_pass(|ctx, pctx| var_definition_helper::set_var_definitions(ctx, pctx.var_proc, pctx.root()?)))
    .add_pass("ReplaceStats", Arc::new(passes::ReplaceStatsPass))
    .add_pass("ReplaceExprs", Arc::new(passes::ReplaceExprentsPass))
    // TODO: preference for this pass
    .add_pass("ResugarMethods", Arc::new(passes::ResugarKotlinMethodsPass))
    .add_pass("CollapseStringConcat", Arc::new(passes::CollapseStringConcatPass))
    .add_pass("ReplaceContinue", pass(|ctx, pctx| label_helper::replace_continue_with_break(ctx, pctx.root()?)))
    .build()
}
