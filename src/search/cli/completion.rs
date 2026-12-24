use std::borrow::Cow;
use std::collections::BTreeSet;
use std::path::MAIN_SEPARATOR;

use clap::CommandFactory;
use rustyline::completion::{Completer, FilenameCompleter, Pair};
use rustyline::highlight::{CmdKind, Highlighter};
use rustyline::hint::Hinter;
use rustyline::validate::Validator;
use rustyline::{Context, Helper};

use super::{Line, Session};
use super::style::{Theme, ACCENT, SUMMARY, TITLE};

pub(super) struct Shell {
  pub(super) session: Session,
  grammar: clap::Command,
  files: FilenameCompleter,
  theme: Theme,
}

impl Shell {
  pub(super) fn new(session: Session, theme: Theme) -> Self {
    let mut grammar = Line::command();
    grammar.build();
    Self { session, grammar, files: FilenameCompleter::new(), theme }
  }

  fn commands(&self, word: &str) -> Vec<Pair> {
    self.grammar.get_subcommands().map(clap::Command::get_name).filter(|name| name.starts_with(word)).map(pair).collect()
  }

  fn classes(&self, jar: Option<usize>, word: &str, entries: bool) -> rustyline::Result<Vec<Pair>> {
    let internal = entries || word.contains('/');
    let prefix = if internal { word.to_owned() } else { word.replace('.', "/") };
    let mut names = BTreeSet::new();
    for name in self.session.class_candidates(jar, &prefix, entries).map_err(|error| std::io::Error::other(error.to_string()))? {
      names.insert(name);
      if names.len() == 80 {
        break;
      }
    }
    Ok(names.into_iter().map(|name| if internal { pair(name) } else { pair(&name.replace('/', ".")) }).collect())
  }

  fn files(&self, line: &str, pos: usize) -> rustyline::Result<(usize, Vec<Pair>)> {
    #[cfg(windows)]
    let normalized = line.replace('/', "\\");
    #[cfg(windows)]
    let line = normalized.as_str();
    let (start, mut matches) = self.files.complete_path(line, pos)?;
    let open_quote = line.get(..start).and_then(|left| left.chars().next_back()).filter(|&ch| ch == '"' || ch == '\'');
    for candidate in &mut matches {
      if candidate.replacement.ends_with(MAIN_SEPARATOR) {
        continue;
      }
      let quote = open_quote.or_else(|| candidate.replacement.starts_with('"').then_some('"'));
      if let Some(quote) = quote {
        if !line.get(pos..).is_some_and(|tail| tail.starts_with(quote)) {
          candidate.replacement.push(quote);
        }
      }
    }
    Ok((start, matches))
  }
}

fn pair(name: &str) -> Pair {
  Pair { display: name.to_owned(), replacement: name.to_owned() }
}

impl Completer for Shell {
  type Candidate = Pair;

  fn complete(&self, line: &str, pos: usize, _: &Context<'_>) -> rustyline::Result<(usize, Vec<Pair>)> {
    let Some(fragment) = line.get(..pos) else { return Ok((pos, Vec::new())) };
    let start = fragment.char_indices().rfind(|(_, ch)| ch.is_whitespace()).map_or(0, |(index, ch)| index + ch.len_utf8());
    let Some((left, word)) = fragment.split_at_checked(start) else { return Ok((pos, Vec::new())) };
    let args: Vec<_> = left.split_whitespace().collect();
    let Some((&verb, args)) = args.split_first() else { return Ok((start, self.commands(word))) };
    if verb == "help" {
      return Ok((start, self.commands(word)));
    }
    if !word.starts_with('-') && matches!(verb, "add" | "refresh") && !matches!(args.last(), Some(&("--jar" | "--jobs"))) {
      return self.files(line, pos);
    }
    if word.starts_with('-') {
      let options = self
        .grammar
        .find_subcommand(verb)
        .into_iter()
        .flat_map(clap::Command::get_arguments)
        .filter_map(clap::Arg::get_long)
        .map(|name| format!("--{name}"))
        .filter(|name| name.starts_with(word))
        .map(|name| pair(&name))
        .collect();
      return Ok((start, options));
    }
    if args.last() == Some(&"--jar") || (args.is_empty() && verb == "remove") {
      let ids = self.session.jar_ids().map(|id| id.to_string()).filter(|id| id.starts_with(word)).map(|id| pair(&id)).collect();
      return Ok((start, ids));
    }
    if verb == "source" {
      let candidates = match args {
        [] => self.classes(None, word, false),
        [id] => id.parse().ok().map_or(Ok(Vec::new()), |jar| self.classes(Some(jar), word, true)),
        ["--jar", id] => id.parse().ok().map_or(Ok(Vec::new()), |jar| self.classes(Some(jar), word, false)),
        _ => Ok(Vec::new()),
      }?;
      return Ok((start, candidates));
    }
    if args.is_empty() && matches!(verb, "classes" | "class-info" | "methods" | "type-refs" | "type-uses" | "subtypes" | "field-refs") {
      return Ok((start, self.classes(None, word, false)?));
    }
    Ok((start, Vec::new()))
  }
}

impl Hinter for Shell {
  type Hint = String;
}

impl Highlighter for Shell {
  fn highlight_prompt<'b, 's: 'b, 'p: 'b>(&'s self, prompt: &'p str, default: bool) -> Cow<'b, str> {
    if default && self.theme.enabled {
      Cow::Owned(self.theme.paint(TITLE, prompt).to_string())
    } else {
      Cow::Borrowed(prompt)
    }
  }

  fn highlight<'l>(&self, line: &'l str, _pos: usize) -> Cow<'l, str> {
    let trimmed = line.trim_start();
    let Some(verb) = trimmed.split_whitespace().next() else { return Cow::Borrowed(line) };
    if self.theme.enabled && self.grammar.find_subcommand(verb).is_some() {
      let leading = &line[..line.len() - trimmed.len()];
      let trailing = &trimmed[verb.len()..];
      Cow::Owned(format!("{leading}{}{trailing}", self.theme.paint(SUMMARY, verb)))
    } else {
      Cow::Borrowed(line)
    }
  }

  fn highlight_char(&self, _line: &str, _pos: usize, kind: CmdKind) -> bool {
    self.theme.enabled && kind != CmdKind::MoveCursor
  }

  fn highlight_candidate<'c>(&self, candidate: &'c str, _completion: rustyline::CompletionType) -> Cow<'c, str> {
    if self.theme.enabled {
      Cow::Owned(self.theme.paint(ACCENT, candidate).to_string())
    } else {
      Cow::Borrowed(candidate)
    }
  }
}
impl Validator for Shell {}
impl Helper for Shell {}
