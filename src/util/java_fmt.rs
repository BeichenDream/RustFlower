//! Number formatting compatible with `Double.toString` / `Float.toString` of Java.

/// Splits a finite, non-zero, positive value formatted with `{:e}` into (digits, exponent),
/// where value = 0.d1d2d3... * 10^(exponent+1), i.e. d1.d2d3... * 10^exponent.
fn split_sci(s: &str) -> (String, i32) {
  let (mantissa, exp) = match s.find('e') {
    Some(pos) => (s.get(..pos).unwrap_or(""), s.get(pos + 1..).unwrap_or("0")),
    None => (s, "0"),
  };
  let digits: String = mantissa.chars().filter(|c| c.is_ascii_digit()).collect();
  let exp: i32 = exp.parse().unwrap_or(0);
  // strip trailing zeros (keep at least one digit)
  let trimmed = digits.trim_end_matches('0');
  let digits = if trimmed.is_empty() { "0".to_string() } else { trimmed.to_string() };
  (digits, exp)
}

fn format_java(neg: bool, digits: &str, exp: i32) -> String {
  let mut out = String::new();
  if neg {
    out.push('-');
  }
  // decimal notation when 10^-3 <= v < 10^7
  if (-3..7).contains(&exp) {
    if exp >= 0 {
      let int_len = (exp + 1) as usize;
      if digits.len() <= int_len {
        out.push_str(digits);
        for _ in digits.len()..int_len {
          out.push('0');
        }
        out.push_str(".0");
      } else {
        out.push_str(digits.get(..int_len).unwrap_or(""));
        out.push('.');
        out.push_str(digits.get(int_len..).unwrap_or(""));
      }
    } else {
      out.push_str("0.");
      for _ in 0..(-exp - 1) {
        out.push('0');
      }
      out.push_str(digits);
    }
  } else {
    let first = digits.get(..1).unwrap_or("0");
    let rest = digits.get(1..).unwrap_or("");
    out.push_str(first);
    out.push('.');
    if rest.is_empty() {
      out.push('0');
    } else {
      out.push_str(rest);
    }
    out.push('E');
    out.push_str(&exp.to_string());
  }
  out
}

/// `Double.toString(double)`
pub fn double_to_string(v: f64) -> String {
  if v.is_nan() {
    return "NaN".to_string();
  }
  if v.is_infinite() {
    return if v > 0.0 { "Infinity".to_string() } else { "-Infinity".to_string() };
  }
  if v == 0.0 {
    return if v.is_sign_negative() { "-0.0".to_string() } else { "0.0".to_string() };
  }
  let neg = v < 0.0;
  let a = v.abs();
  let (mut digits, mut exp) = split_sci(&format!("{:e}", a));
  if digits.len() == 1 {
    // Java picks the decimal of length 1 or 2 closest to the value when the shortest has 1 digit
    let two = format!("{:.1e}", a);
    if two.parse::<f64>().ok() == Some(a) {
      let (d2, e2) = split_sci(&two);
      digits = d2;
      exp = e2;
    }
  }
  format_java(neg, &digits, exp)
}

/// `Float.toString(float)`
pub fn float_to_string(v: f32) -> String {
  if v.is_nan() {
    return "NaN".to_string();
  }
  if v.is_infinite() {
    return if v > 0.0 { "Infinity".to_string() } else { "-Infinity".to_string() };
  }
  if v == 0.0 {
    return if v.is_sign_negative() { "-0.0".to_string() } else { "0.0".to_string() };
  }
  let neg = v < 0.0;
  let a = v.abs();
  let (mut digits, mut exp) = split_sci(&format!("{:e}", a));
  if digits.len() == 1 {
    let two = format!("{:.1e}", a);
    if two.parse::<f32>().ok() == Some(a) {
      let (d2, e2) = split_sci(&two);
      digits = d2;
      exp = e2;
    }
  }
  format_java(neg, &digits, exp)
}

/// `Integer.toHexString(int)`
pub fn int_to_hex(v: i32) -> String {
  format!("{:x}", v as u32)
}

/// `Long.toHexString(long)`
pub fn long_to_hex(v: i64) -> String {
  format!("{:x}", v as u64)
}

/// `Integer.toOctalString(int)`
pub fn int_to_octal(v: i32) -> String {
  format!("{:o}", v as u32)
}

#[cfg(test)]
mod tests {
  use super::*;

  #[test]
  fn doubles() {
    assert_eq!(double_to_string(1.0), "1.0");
    assert_eq!(double_to_string(0.001), "0.001");
    assert_eq!(double_to_string(0.0001), "1.0E-4");
    assert_eq!(double_to_string(1e7), "1.0E7");
    assert_eq!(double_to_string(1234567.0), "1234567.0");
    assert_eq!(double_to_string(-2.5), "-2.5");
    assert_eq!(double_to_string(1.7976931348623157E308), "1.7976931348623157E308");
    assert_eq!(double_to_string(4.9E-324), "4.9E-324");
    assert_eq!(float_to_string(3.4028235E38), "3.4028235E38");
    assert_eq!(float_to_string(0.1), "0.1");
    assert_eq!(float_to_string(1.4E-45), "1.4E-45");
  }
}
