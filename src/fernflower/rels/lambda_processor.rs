//! Port of `LambdaProcessor`: creates lambda class nodes for `invokedynamic` lambda factories.

use foldhash::{HashMap, HashMapExt};

use crate::code::code_constants::OPC_INVOKEDYNAMIC;
use crate::error::{DecompError, Result};
use crate::fernflower::classes_processor::{ClassNode, NodeType};
use crate::ir::ctx::Ctx;
use crate::ir::NodeId;
use crate::structs::consts::PooledConstant;
use crate::structs::gen::descriptor::MethodDescriptor;
use crate::util::depth;
use crate::util::interpreter_util::make_unique_key;

const JAVAC_LAMBDA_CLASS: &str = "java/lang/invoke/LambdaMetafactory";
const JAVAC_LAMBDA_METHOD: &str = "metafactory";
const JAVAC_LAMBDA_ALT_METHOD: &str = "altMetafactory";

/// Sorts nested class nodes by qualified class name (`Collections.sort(nested)`, stable).
pub fn sort_nested(ctx: &mut Ctx, node: NodeId) -> Result<()> {
  let mut keyed: Vec<(String, NodeId)> = Vec::new();
  for n in ctx.node(node)?.nested.clone() {
    keyed.push((ctx.node(n)?.class_struct.qualified_name.clone(), n));
  }
  keyed.sort_by(|a, b| crate::util::java_chars::java_compare(&a.0, &b.0));
  ctx.node_mut(node)?.nested = keyed.into_iter().map(|(_, n)| n).collect();
  Ok(())
}

/// `LambdaProcessor.processClass(node)`
pub fn process_class(ctx: &mut Ctx, node: NodeId) -> Result<()> {
  let _g = depth::guard()?;
  for child in ctx.node(node)?.nested.clone() {
    process_class(ctx, child)?;
  }

  let cl = ctx.node(node)?.class_struct.clone();

  if !cl.get_version().has_lambdas() {
    // lambda beginning with Java 8
    return Ok(());
  }

  let bootstrap = match cl.attributes.bootstrap_methods() {
    Some(b) if b.methods_number() > 0 => b.clone(),
    _ => return Ok(()), // no bootstrap constants in pool
  };

  let mut lambda_methods: Vec<bool> = vec![false; bootstrap.methods_number()];

  // find lambda bootstrap constants
  for (i, slot) in lambda_methods.iter_mut().enumerate() {
    let method_ref = bootstrap.method_reference(i)?; // method handle

    // FIXME: extend for Eclipse etc. at some point
    if method_ref.classname.as_deref() == Some(JAVAC_LAMBDA_CLASS)
      && (&*method_ref.elementname == JAVAC_LAMBDA_METHOD || &*method_ref.elementname == JAVAC_LAMBDA_ALT_METHOD)
    {
      *slot = true;
    }
  }

  if !lambda_methods.iter().any(|b| *b) {
    return Ok(()); // no lambda bootstrap constant found
  }

  let mut map_methods_lambda: HashMap<String, String> = HashMap::new();

  // iterate over code and find invocations of bootstrap methods. Replace them with anonymous classes.
  for mt in cl.get_methods().iter() {
    let seq = match mt.get_instruction_sequence(cl.pool())? {
      Some(s) => s,
      None => continue,
    };
    for instr in seq.iter() {
      if instr.opcode != OPC_INVOKEDYNAMIC {
        continue;
      }
      let invoke_dynamic = cl.pool().get_link_constant(instr.operand(0)?)?;

      let bidx = usize::from(invoke_dynamic.index1);
      if !lambda_methods.get(bidx).copied().unwrap_or(false) {
        continue;
      }
      // lambda invocation found
      let bootstrap_arguments = bootstrap.method_arguments(bidx)?;
      let md = MethodDescriptor::parse(&invoke_dynamic.descriptor)?;

      let lambda_class_name = md.ret.val().to_string();
      let lambda_method_name = invoke_dynamic.elementname.clone();
      let lambda_method_descriptor = match bootstrap_arguments.get(2) {
        Some(Some(PooledConstant::Primitive(p))) => p.get_string().to_string(), // method type
        _ => return Err(DecompError::class_cast("bootstrap argument 2 is not a PrimitiveConstant")),
      };

      let content_method_handle = match bootstrap_arguments.get(1) {
        Some(Some(PooledConstant::Link(l))) => l.clone(),
        _ => return Err(DecompError::class_cast("bootstrap argument 1 is not a LinkConstant")),
      };

      let mut node_lambda = ClassNode::new_lambda(
        content_method_handle.class(),
        &content_method_handle.elementname,
        &content_method_handle.descriptor,
        i32::from(content_method_handle.index1),
        &lambda_class_name,
        &lambda_method_name,
        &lambda_method_descriptor,
        cl.clone(),
      )?;
      let simple_name = format!("{}##Lambda_{}_{}", cl.qualified_name, invoke_dynamic.index1, invoke_dynamic.index2);
      node_lambda.simple_name = Some(simple_name.clone());
      node_lambda.enclosing_method = Some(make_unique_key(&mt.name, &mt.descriptor));
      node_lambda.parent = Some(node);

      let is_method_reference = node_lambda.lambda()?.is_method_reference;
      let content_key = node_lambda.lambda()?.content_method_key.clone();

      let id = ctx.add_node(node_lambda);
      ctx.node_mut(node)?.nested.push(id);

      ctx.put_root_class(simple_name.clone(), id);
      if !is_method_reference {
        map_methods_lambda.insert(content_key, simple_name);
      }
    }
  }

  sort_nested(ctx, node)?;

  // build class hierarchy on lambda
  for nd in ctx.node(node)?.nested.clone() {
    if ctx.node(nd)?.type_ != NodeType::Lambda {
      continue;
    }
    let em = ctx.node(nd)?.enclosing_method.clone().unwrap_or_default();
    if let Some(parent_class_name) = map_methods_lambda.get(&em) {
      let parent_class = ctx.class_node(parent_class_name).ok_or_else(|| DecompError::null(format!("lambda node {} not found", parent_class_name)))?;

      if nd == parent_class {
        let qn = ctx.node(nd)?.class_struct.qualified_name.clone();
        return Err(DecompError::illegal_state(format!("Lambda {} is recursive?!", qn)));
      }
      ctx.node_mut(parent_class)?.nested.push(nd);
      ctx.node_mut(nd)?.parent = Some(parent_class);
      // TODO: is this needed?
      //          Collections.sort(parent_class.nested);
    }
  }

  // FIXME: mixed hierarchy?
  Ok(())
}
