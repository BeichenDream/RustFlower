//! Port of `OptionParser`: command line options (`--long-name=value`, `-abc=value`).

use foldhash::HashMap;

use crate::fernflower::extern_::preferences;

const CUSTOM_CHECKS: [&str; 6] = ["-e=", "--add-external=", "-only=", "--only=", "-s", "--silent"];

fn short_to_long(short: &str) -> Option<&'static str> {
  // Hardcode old JAD varnaming from the plugin
  match short {
    "jvn" => return Some("jad-style-variable-naming"),
    "jpr" => return Some("jad-style-parameter-naming"),
    _ => {}
  }
  preferences::all_options().into_iter().find(|o| o.short_name == Some(short)).map(|o| o.key)
}

/// `OptionParser.parse(arg, options)`: returns `false` for arguments that are no options.
pub fn parse(arg: &str, options: &mut HashMap<String, String>) -> bool {
  if CUSTOM_CHECKS.iter().any(|c| arg.starts_with(c)) {
    return false;
  }

  let arg = match arg.strip_prefix("--") {
    Some(a) => a,
    None => {
      parse_short(arg, options);
      return true;
    }
  };

  match arg.find('=') {
    None => match arg.strip_prefix("no-") {
      Some(k) => {
        options.insert(k.to_string(), "0".to_string());
      }
      None => {
        options.insert(arg.to_string(), "1".to_string());
      }
    },
    Some(index) => {
      let key = arg.get(..index).unwrap_or("");
      let mut value = arg.get(index + 1..).unwrap_or("").to_string();
      if value.eq_ignore_ascii_case("true") {
        value = "1".to_string();
      } else if value.eq_ignore_ascii_case("false") {
        value = "0".to_string();
      }

      options.insert(key.to_string(), value);
    }
  }
  true
}

/// `OptionParser.parseShort(arg, options)`: `-abc=value`
pub fn parse_short(arg: &str, options: &mut HashMap<String, String>) {
  let units: Vec<char> = arg.chars().collect();
  let short_name: String = units.iter().skip(1).take(3).collect();
  let value: String = units.iter().skip(5).collect();
  let long_name = short_to_long(&short_name).map(|s| s.to_string()).unwrap_or(short_name);
  parse(&format!("--{}={}", long_name, value), options);
}
