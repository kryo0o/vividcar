//! Runs a user-supplied decoder for codecs nothing local implements (AVS3-P3 being the motivating
//! case).
//!
//! Unlike the C# version — which substituted paths into a string and handed it to `cmd.exe /c` /
//! `/bin/sh -c`, breaking on spaces and allowing shell metacharacters in file names to run — the
//! template is tokenised into an argv vector and the program is executed directly. No shell is
//! involved, so paths with spaces, `&`, `^` or quotes work as-is.

use crate::error::{CancelToken, Error, Reporter, Result};
use crate::tools::ffmpeg::run_process;
use std::path::Path;

pub struct ExternalDecoder {
    template: String,
}

impl ExternalDecoder {
    pub fn new(template: &str) -> Result<Self> {
        if template.trim().is_empty() {
            return Err(Error::conversion("The external decoder command template is empty."));
        }
        Ok(Self {
            template: template.to_owned(),
        })
    }

    /// True when the template references both required placeholders.
    pub fn is_usable(&self) -> std::result::Result<(), String> {
        if !self.template.contains("{input}") {
            return Err("the decoder command must contain {input}".to_owned());
        }
        if !self.template.contains("{output}") {
            return Err("the decoder command must contain {output}".to_owned());
        }
        Ok(())
    }

    /// Expands the template for one job into an argv vector (program first).
    pub fn build_argv(&self, input: &str, output: &str, channels: u32, sample_rate: u32) -> Vec<String> {
        split_command_line(&self.template)
            .into_iter()
            .map(|token| {
                token
                    .replace("{input}", input)
                    .replace("{output}", output)
                    .replace("{channels}", &channels.to_string())
                    .replace("{sampleRate}", &sample_rate.to_string())
            })
            .collect()
    }

    /// Runs the decoder and verifies it produced a usable WAV file.
    pub fn decode(
        &self,
        input: &Path,
        output: &Path,
        channels: u32,
        sample_rate: u32,
        reporter: &Reporter,
        cancel: &CancelToken,
    ) -> Result<()> {
        let argv = self.build_argv(
            &input.to_string_lossy(),
            &output.to_string_lossy(),
            channels,
            sample_rate,
        );
        if argv.is_empty() {
            return Err(Error::conversion("The external decoder command is empty."));
        }
        reporter.log(format!("decoder   : {}", argv.join(" ")));

        if output.exists() {
            std::fs::remove_file(output)?;
        }

        let program = Path::new(&argv[0]);
        let result = run_process(program, &argv[1..], cancel)?;
        if !result.succeeded() {
            let detail = if result.stderr.trim().is_empty() { result.stdout } else { result.stderr };
            return Err(Error::conversion(format!(
                "The external decoder exited with code {}.\n{}",
                result.exit_code,
                truncate(&detail, 2000)
            )));
        }

        let size = std::fs::metadata(output).map(|m| m.len()).unwrap_or(0);
        if size < 44 {
            return Err(Error::conversion(format!(
                "The external decoder reported success but produced no usable WAV file. \
                 The command must write its PCM output to the path given by {{output}} ({}).",
                output.display()
            )));
        }

        reporter.log(format!("decoder   : produced {size} bytes of PCM"));
        Ok(())
    }
}

/// Splits a command line into tokens. Double quotes group a token and are removed; backslashes are
/// literal (Windows paths). This is deliberately simpler than a POSIX shell: the template is a
/// command plus arguments, not a script.
pub fn split_command_line(template: &str) -> Vec<String> {
    let mut tokens = Vec::new();
    let mut current = String::new();
    let mut in_quotes = false;
    let mut has_token = false;

    for ch in template.chars() {
        match ch {
            '"' => {
                in_quotes = !in_quotes;
                has_token = true;
            }
            c if c.is_whitespace() && !in_quotes => {
                if has_token {
                    tokens.push(std::mem::take(&mut current));
                    has_token = false;
                }
            }
            c => {
                current.push(c);
                has_token = true;
            }
        }
    }
    if has_token {
        tokens.push(current);
    }
    tokens
}

fn truncate(text: &str, limit: usize) -> String {
    if text.len() <= limit {
        text.to_owned()
    } else {
        let mut end = limit;
        while end > 0 && !text.is_char_boundary(end) {
            end -= 1;
        }
        format!("{}...", &text[..end])
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tokenises_quoted_paths_without_shell() {
        let tokens = split_command_line(r#""C:\Program Files\dec\dec.exe" -i "{input}" -o "{output}" --ch {channels}"#);
        assert_eq!(tokens[0], r"C:\Program Files\dec\dec.exe");
        assert_eq!(tokens[1], "-i");
        assert_eq!(tokens[2], "{input}");
        assert_eq!(tokens[6], "{channels}");

        let decoder = ExternalDecoder::new(r#""C:\Program Files\dec\dec.exe" -i "{input}" -o "{output}""#).unwrap();
        assert!(decoder.is_usable().is_ok());
        let argv = decoder.build_argv(r"C:\a & b\song.av3a", r"C:\out\song.wav", 8, 48000);
        // The ampersand stays inside one argument — no shell can interpret it.
        assert_eq!(argv[2], r"C:\a & b\song.av3a");
        assert_eq!(argv[4], r"C:\out\song.wav");
    }

    #[test]
    fn rejects_template_without_placeholders() {
        let decoder = ExternalDecoder::new("dec.exe -i {input}").unwrap();
        assert!(decoder.is_usable().is_err());
    }
}
