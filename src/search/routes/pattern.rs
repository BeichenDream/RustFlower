use std::cmp::Reverse;

use percent_encoding::percent_decode_str;
use regex::RegexBuilder;
use url::Url;

use super::super::model::Result;
use crate::DecompError;

/// Paths are relative to the deployed application. The authority, query and
/// fragment never participate in matching and are not retained in the reply.
pub(super) fn request_path(url: &str, context: Option<&str>) -> Result<String> {
  let invalid = DecompError::illegal_argument;
  let input = url.trim();
  if input.is_empty() {
    return Err(invalid("url must be a non-empty path or HTTP(S) URL").into());
  }
  let parsed;
  let raw = if input.starts_with('/') {
    input.split(['?', '#']).next().unwrap_or_default()
  } else {
    parsed = match Url::parse(input) {
      Ok(url) if matches!(url.scheme(), "http" | "https") => url,
      Ok(_) => return Err(invalid("expected an HTTP(S) URL or a request path").into()),
      Err(url::ParseError::RelativeUrlWithoutBase) => Url::parse("http://localhost/")?.join(input)?,
      Err(_) => return Err(invalid("invalid request URL").into()),
    };
    parsed.path()
  };
  let mut path = String::with_capacity(raw.len());
  for (i, part) in raw.split('/').enumerate() {
    if i > 0 {
      path.push('/');
    }
    let part = part.split_once(';').map_or(part, |(value, _)| value);
    let value = percent_decode_str(part).decode_utf8().map_err(|_| invalid("invalid UTF-8 in URL path"))?;
    if value.contains(['/', '\\']) || value.chars().any(char::is_control) {
      return Err(invalid("ambiguous path separator or control character in URL path").into());
    }
    path.push_str(&value);
  }
  let context = context.unwrap_or_default().trim_end_matches('/');
  if !context.is_empty() {
    if !context.starts_with('/') || strip_prefix(&path, context).is_none() {
      return Err(invalid("context_path must be a leading path segment such as /catalog").into());
    }
    path.drain(..context.len());
  }
  if path.is_empty() {
    path.push('/');
  }
  Ok(path)
}

/// A servlet path prefix must end on a segment boundary, including the
/// case where the requested path equals the prefix itself.
pub(super) fn strip_prefix<'a>(path: &'a str, prefix: &str) -> Option<&'a str> {
  match path.strip_prefix(prefix)? {
    "" => Some("/"),
    tail if tail.starts_with('/') => Some(tail),
    _ => None,
  }
}

#[derive(Clone, Copy, Eq, PartialEq, Ord, PartialOrd)]
pub(super) enum ServletMatch {
  Default,
  Extension,
  Prefix(usize),
  Exact,
}

pub(super) fn servlet(pattern: &str, path: &str, filter: bool) -> Option<ServletMatch> {
  if pattern == "/" && !filter {
    return Some(ServletMatch::Default);
  }
  if pattern == path || (pattern.is_empty() && path == "/") {
    return Some(ServletMatch::Exact);
  }
  if let Some(prefix) = pattern.strip_suffix("/*") {
    return strip_prefix(path, prefix).map(|_| ServletMatch::Prefix(prefix.len()));
  }
  if let Some(extension) = pattern.strip_prefix("*.") {
    let (_, actual) = path.rsplit('/').next()?.rsplit_once('.')?;
    return (actual == extension).then_some(ServletMatch::Extension);
  }
  None
}

/// Lower ranks win. Keep equal candidates when a path alone cannot
/// distinguish overloads (e.g. request headers or media type constraints).
#[derive(Clone, Copy, Eq, PartialEq, Ord, PartialOrd)]
pub(super) struct Specificity {
  catch_all: bool,
  cost: usize,
  wildcards: usize,
  length: Reverse<usize>,
}

impl Specificity {
  fn literal(len: usize) -> Self {
    Self { catch_all: false, cost: 0, wildcards: 0, length: Reverse(len) }
  }
}

/// Most mappings are literals or whole-segment variables. Match those by
/// borrowing the two strings. Use regex for embedded or constrained variables.
pub(super) fn handler(pattern: &str, path: &str, framework: &str) -> Result<Option<Specificity>> {
  if framework == "httpserver" {
    // HttpServer chooses the longest literal prefix, even within a segment.
    return Ok(path.starts_with(pattern).then(|| Specificity::literal(pattern.len())));
  }
  if framework == "jaxws" {
    return Ok(servlet(pattern, path, false).map(|rank| Specificity {
      catch_all: rank == ServletMatch::Default,
      cost: match rank { ServletMatch::Exact => 0, ServletMatch::Prefix(_) => 1, _ => 2 },
      wildcards: 0,
      length: Reverse(pattern.len()),
    }));
  }
  if let Some(regex) = pattern.strip_prefix("regex:") {
    let expr = RegexBuilder::new(&format!(r"\A(?:{regex})\z")).size_limit(1024 * 1024).build()?;
    let mut score = Specificity::literal(0);
    score.cost = 1;
    return Ok(expr.is_match(path).then_some(score));
  }
  let play = framework == "play";
  let named = matches!(framework, "play" | "vertx" | "quarkus" | "spark" | "jooby" | "ratpack" | "vaadin" | "javalin" | "armeria");
  let special = |ch| matches!(ch, '{' | '*' | '?') || (named && ch == ':') || (play && ch == '$') || (framework == "javalin" && ch == '<');
  let Some(first) = pattern.find(special) else {
    return Ok((pattern == path).then(|| Specificity::literal(pattern.len())));
  };
  let prefix = pattern.get(..first).unwrap_or_default().trim_end_matches('/');
  if !path.starts_with(prefix) {
    return Ok(None);
  }
  let mut score = Specificity::literal(0);
  let mut parts = path.split('/').peekable();
  let mut segments = pattern.split('/').peekable();
  while let Some(segment) = segments.next() {
    if segments.peek().is_none() && (segment == "**" || segment.starts_with("{*")
      || (matches!(framework, "play" | "vertx" | "quarkus" | "nutz" | "spark") && segment.starts_with('*'))
      || (framework == "javalin" && segment.starts_with('<') && segment.ends_with('>'))
      || (framework == "vaadin" && segment.starts_with(':') && segment.ends_with('*'))) {
      score.catch_all = true;
      return Ok(Some(score));
    }
    if segments.peek().is_none() && parts.peek().is_none_or(|part| part.is_empty())
      && ((framework == "vaadin" && segment.starts_with(':') && segment.ends_with('?')) || (framework == "solon" && segment == "?"))
    {
      score.cost += 1;
      return Ok(Some(score));
    }
    if segment == "**" {
      return complex_handler(pattern, path, play);
    }
    let Some(value) = parts.next() else { return Ok(None) };
    if !segment.contains(special) {
      if segment != value {
        return Ok(None);
      }
      score.length.0 += segment.len() + 1;
    } else if segment == "*" {
      score.cost += 1;
      score.wildcards += 1;
      score.length.0 += 2;
    } else if (segment.starts_with('{') && segment.ends_with('}') && !segment.contains(':') && segment.matches('{').count() == 1)
      || (named && segment.starts_with(':')) || (framework == "nutz" && segment == "?")
    {
      if value.is_empty() {
        return Ok(None);
      }
      score.cost += 1;
      score.length.0 += 2;
    } else {
      return complex_handler(pattern, path, play);
    }
  }
  Ok(parts.next().is_none().then_some(score))
}

fn end_variable(input: &str) -> Option<usize> {
  let mut depth = 0;
  let mut escaped = false;
  let mut in_class = false;
  for (pos, ch) in input.char_indices() {
    if escaped {
      escaped = false;
      continue;
    }
    match ch {
      '\\' => escaped = true,
      '[' => in_class = true,
      ']' => in_class = false,
      '{' if !in_class => depth += 1,
      '}' if !in_class && depth == 0 => return Some(pos),
      '}' if !in_class => depth -= 1,
      _ => {}
    }
  }
  None
}

fn complex_handler(pattern: &str, path: &str, play: bool) -> Result<Option<Specificity>> {
  let invalid = || DecompError::illegal_argument("unsupported route template");
  let mut input = pattern;
  let mut expr = String::from(r"\A");
  let mut score = Specificity::literal(0);
  while !input.is_empty() {
    let size = input.find(|ch| matches!(ch, '{' | '*' | '?') || (play && matches!(ch, ':' | '$'))).unwrap_or(input.len());
    let (text, tail) = input.split_at(size);
    expr.push_str(&regex::escape(text));
    score.length.0 += text.len();
    if tail.is_empty() {
      break;
    }
    score.length.0 += 1;
    score.cost += 1;
    if let Some(rest) = tail.strip_prefix('{') {
      let (var, after) = rest.split_at(end_variable(rest).ok_or_else(invalid)?);
      input = after.strip_prefix('}').ok_or_else(invalid)?;
      if let Some((_, constraint)) = var.split_once(':') {
        expr.push_str("(?:");
        expr.push_str(constraint);
        expr.push(')');
      } else if var.starts_with('*') {
        score.catch_all = true;
        expr.push_str(".*");
      } else {
        expr.push_str("[^/]+");
      }
    } else if let Some(rest) = tail.strip_prefix("**") {
      score.catch_all = true;
      if expr.ends_with('/') && (rest.is_empty() || rest.starts_with('/')) {
        expr.pop();
        expr.push_str("(?:/.*)?");
      } else {
        expr.push_str(".*");
      }
      input = rest;
    } else if play && tail.starts_with('$') {
      let (_, constraint) = tail.split_once('<').ok_or_else(invalid)?;
      let (regex, rest) = constraint.split_once('>').ok_or_else(invalid)?;
      expr.push_str("(?:");
      expr.push_str(regex);
      expr.push(')');
      input = rest;
    } else if play && tail.starts_with([':', '*']) {
      expr.push_str(if tail.starts_with('*') { ".*" } else { "[^/]+" });
      input = tail.find('/').and_then(|pos| tail.get(pos..)).unwrap_or_default();
    } else {
      score.wildcards += 1;
      expr.push_str(if tail.starts_with('?') { "[^/]" } else { "[^/]*" });
      input = tail.get(1..).ok_or_else(invalid)?;
    }
  }
  expr.push_str(r"\z");
  let re = RegexBuilder::new(&expr).size_limit(1024 * 1024).build()?;
  Ok(re.is_match(path).then_some(score))
}
