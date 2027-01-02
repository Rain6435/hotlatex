use std::collections::BTreeMap;
use std::convert::Infallible;

use super::*;

#[derive(Default)]
struct Folder {
    files: BTreeMap<String, Vec<u8>>,
    jobs: BTreeMap<String, String>,
}

impl Files for Folder {
    type Error = Infallible;

    fn read(&mut self, path: &str) -> Result<Option<Vec<u8>>, Infallible> {
        Ok(self.files.get(path).cloned())
    }

    fn write(&mut self, path: &str, contents: &[u8]) -> Result<(), Infallible> {
        self.files.insert(path.to_owned(), contents.to_vec());
        Ok(())
    }

    fn remove(&mut self, path: &str) -> Result<(), Infallible> {
        self.files.remove(path);
        Ok(())
    }

    fn request(&mut self, result: &str, job: &str) -> Result<(), Infallible> {
        self.jobs.insert(result.to_owned(), job.to_owned());
        Ok(())
    }
}

impl Folder {
    fn with(path: &str, contents: &str) -> Self {
        let mut folder = Self::default();
        folder.files.insert(path.into(), contents.into());
        folder
    }

    fn run(&mut self, command: &str) -> Option<i32> {
        let Ok(status) = run(command, self);
        status
    }

    fn text(&self, path: &str) -> &str {
        self.files
            .get(path)
            .map_or("(missing)", |bytes| std::str::from_utf8(bytes).unwrap())
    }
}

#[test]
fn finds_out_which_programs_there_are() {
    let mut folder = Folder::default();
    let status = folder.run("command -v pygmentize && touch main.aex");
    assert_eq!((status, folder.text("main.aex")), (Some(0), ""));
    assert_eq!(folder.run("command -v inkscape && touch x.aex"), Some(1));
    assert_eq!(folder.text("x.aex"), "(missing)");
    assert_eq!(folder.run("uname -s > \"main.w18\""), Some(0));
    assert_eq!(folder.text("main.w18"), "Linux\n");
}

#[test]
fn moves_and_removes_files() {
    let mut folder = Folder::with("a b", "1");
    assert_eq!(folder.run("mkdir -p _minted-main"), Some(0));
    assert_eq!(folder.run("mv -f 'a b' _minted-main/c"), Some(0));
    assert_eq!(folder.text("_minted-main/c"), "1");
    assert_eq!(folder.run("rm -- \"_minted-main/c\""), Some(0));
    assert!(folder.files.is_empty());
    assert_eq!(folder.run("mv a b"), Some(1));
}

#[test]
fn understands_redirections_and_folders() {
    let mut folder = Folder::with("a/b", "1");
    assert_eq!(folder.run("cp a/b c 2>/dev/null"), Some(0));
    assert_eq!(folder.run("cp a/b d/ >/dev/null 2>&1"), Some(0));
    assert_eq!((folder.text("c"), folder.text("d/b")), ("1", "1"));
    assert_eq!(folder.run("uname 1> e 2>f"), Some(0));
    assert_eq!(
        (folder.text("e"), folder.text("f")),
        ("Linux\n", "(missing)")
    );
    assert_eq!(folder.run("kpsewhich a/b > e; rm c"), Some(0));
    assert_eq!((folder.text("e"), folder.text("c")), ("a/b\n", "(missing)"));
}

#[test]
fn escapes_without_an_end_take_linear_time() {
    let mut folder = Folder::with("in", &"(".repeat(2_000_000));
    let command = "pygmentize -l c -f latex -P 'escapeinside=()' -o out in";
    assert_eq!(folder.run(command), Some(0));
    assert!(folder.text("out").contains("((("));
}

#[test]
fn refuses_everything_else() {
    let mut folder = Folder::with("a", "1");
    for command in [
        "",
        "inkscape a.svg",
        "rm a | cat",
        "rm $HOME",
        "rm *",
        "rm `cat a`",
        "rm 'a",
        "rm a & rm b",
        "&& rm a",
        "> a",
        "python3 -c \"print(1)\"",
        "python3 a",
        "pygmentize --help",
    ] {
        assert_eq!(folder.run(command), None, "{command}");
    }
    assert_eq!(folder.text("a"), "1");
}

const CALL: &str = "pygmentize -l 'python' -f latex -P commandprefix=PYG -F tokenmerge \
    -P stripnl=False -o out.pyg main.pyg";

#[test]
fn shows_code_without_colours_until_pygments_has_run() {
    let mut folder = Folder::with("main.pyg", "x = {'a_b'} # é\\\n\n");
    assert_eq!(folder.run(CALL), Some(0));
    assert_eq!(
        folder.text("out.pyg"),
        "\\begin{Verbatim}[commandchars=\\\\\\{\\}]\n\
         x = \\PYGZob{}\\PYGZsq{}a\\PYGZus{}b\\PYGZsq{}\\PYGZcb{} \\PYGZsh{} é\\PYGZbs{}\n\n\
         \\end{Verbatim}\n"
    );

    let jobs = folder.jobs.iter();
    let input = batch(jobs.map(|(result, job)| (result.as_str(), job.as_str())));
    let input: serde_json::Value = serde_json::from_str(&input).unwrap();
    let (result, job) = input.as_object().unwrap().iter().next().unwrap();
    assert!(result.starts_with(RESULTS));
    assert_eq!(job["files"]["main.pyg"], "x = {'a_b'} # Ã©\\\n\n");
    let arguments = "-l python -f latex -P commandprefix=PYG -F tokenmerge -P stripnl=False -o out.pyg main.pyg";
    let arguments: Vec<&str> = arguments.split(' ').collect();
    assert_eq!(job["arguments"], serde_json::json!(arguments));

    folder.files.insert(result.clone(), b"0\ncolours".to_vec());
    folder.jobs.clear();
    assert_eq!(folder.run(CALL), Some(0));
    assert_eq!(folder.text("out.pyg"), "colours");
    assert!(folder.jobs.is_empty());

    // Other code needs another run.
    folder.files.insert("main.pyg".into(), b"y".to_vec());
    assert_eq!(folder.run(CALL), Some(0));
    assert_eq!(folder.jobs.len(), 1);
}

#[test]
fn reports_what_pygments_refuses() {
    let mut folder = Folder::with("main.pyg", "x");
    folder.run(CALL);
    let result = folder.jobs.keys().next().unwrap().clone();
    let message = b"1\nError: no lexer for alias 'x' found\nUsage".to_vec();
    assert_eq!(
        warning(&message).as_deref(),
        Some("Pygments: no lexer for alias 'x' found")
    );
    folder.files.remove("out.pyg");
    folder.files.insert(result, message);
    assert_eq!(folder.run(CALL), Some(1));
    assert_eq!(folder.text("out.pyg"), "(missing)");
    assert_eq!(warning(b"0\n1\n"), None);
    assert_eq!(
        warning(&failure("it stopped")).as_deref(),
        Some("Pygments: it stopped")
    );
}

#[test]
fn writes_a_style_without_colours() {
    let mut folder = Folder::default();
    let command =
        "pygmentize -S default -f latex -P commandprefix=PYG > _minted-main/default.pygstyle";
    assert_eq!(folder.run(command), Some(0));
    let style = folder.text("_minted-main/default.pygstyle");
    assert!(style.contains("\\def\\PYG#1#2{#2}"), "{style}");
    assert!(style.contains("\\def\\PYGZbs{\\char`\\\\}"), "{style}");
    assert_eq!(folder.jobs.len(), 1);
}

#[test]
fn applies_the_options_that_change_the_text() {
    let mut folder = Folder::with("in", "\n    a|$x$|\n\n  b\n\n");
    let command = "pygmentize -l c -f latex -F gobble:n=4 -P 'escapeinside=||' -P 'verboptions=a=b' \
        -o out in";
    assert_eq!(folder.run(command), Some(0));
    assert_eq!(
        folder.text("out"),
        "\\begin{Verbatim}[commandchars=\\\\\\{\\},codes={\\catcode`\\$=3\\catcode`\\^=7\
         \\catcode`\\_=8\\relax},a=b]\na$x$\n\n\n\\end{Verbatim}\n"
    );
    assert_eq!(
        folder.run("pygmentize -l c -f latex -o out missing"),
        Some(1)
    );
}

#[test]
fn keeps_other_encodings() {
    let mut folder = Folder::default();
    folder.files.insert("in".into(), b"\xe9_".to_vec());
    folder.run("pygmentize -l c -f latex -o out in");
    let output = &folder.files["out"];
    assert!(output.windows(8).any(|part| part == b"\xe9\\PYZus{"));
}

#[test]
fn finds_files_with_kpsewhich() {
    let mut folder = Folder::with("in", "x");
    let command = "pygmentize -l c -f latex -o out `kpsewhich in || in`";
    assert_eq!(folder.run(command), Some(0));
    assert!(folder.files.contains_key("out"));
}

/// The command of `minted` 2.9 for the option `autogobble`.
fn autogobble(first: i32, last: i32) -> String {
    format!(
        r#"python3 -c "import sys; import os; import textwrap; from io import open; fname = os.path.expanduser(os.path.expandvars(\"a.pyg\")); f = open(fname, \"r\", encoding=\"utf8\") if os.path.isfile(fname) else None; t = f.readlines() if f is not None else None; t_opt = t if t is not None else []; f.close() if f is not None else None; tmpfname = os.path.expanduser(os.path.expandvars(\"b.pyg\")); f = open(tmpfname, \"w\", encoding=\"utf8\") if t is not None else None; fvstartnum = {first}; fvstopnum = {last}; s = max(0, fvstartnum-1); e = max(s, fvstopnum) if fvstopnum > 0 else len(t_opt); [f.write(textwrap.dedent(\"\".join(x))) for x in (t_opt[0:s], t_opt[s:e], t_opt[e:]) if x and t is not None]; f.close() if t is not None else os.remove(tmpfname);""#
    )
}

#[test]
fn shifts_code_to_the_left() {
    let mut folder = Folder::with("a.pyg", "  a\n \n\t\n    b\n   c\n");
    assert_eq!(folder.run(&autogobble(0, 0)), Some(0));
    assert_eq!(folder.text("b.pyg"), "a\n\n\n  b\n c\n");
    assert_eq!(folder.run(&autogobble(4, 5)), Some(0));
    assert_eq!(folder.text("b.pyg"), "a\n\n\n b\nc\n");
    assert_eq!(folder.run(&autogobble(9, 7)), Some(0));
    assert_eq!(folder.text("b.pyg"), "a\n\n\n  b\n c\n");
    folder.files.remove("a.pyg");
    assert_eq!(folder.run(&autogobble(0, 0)), Some(0));
    assert_eq!(folder.text("b.pyg"), "(missing)");
}

#[test]
fn recognizes_latexminted_and_version() {
    let mut folder = Folder::default();
    assert_eq!(folder.run("command -v latexminted"), Some(0));
    assert_eq!(folder.run("which latexminted"), Some(0));
    assert_eq!(folder.run("latexminted --version > ver.txt"), Some(0));
    assert!(folder.text("ver.txt").starts_with("latexminted "));
    assert_eq!(folder.run("latexminted -V > ver2.txt"), Some(0));
    assert_eq!(folder.text("ver.txt"), folder.text("ver2.txt"));
}

#[test]
fn answers_latexminted_config_and_clean() {
    let hash = "FAD58DE7366495DB4650CFEFAC2FCD61";
    let data = r#"{ "command": "config", "jobname": "main", "timestamp": "20241102175424", "cachedir": "_minted", }"#;
    let mut folder = Folder::with(&format!("_{hash}.data.minted"), data);
    assert_eq!(
        folder.run(&format!(
            "latexminted config --timestamp 20241102175424 {hash}"
        )),
        Some(0)
    );
    let config = folder.text(&format!("_{hash}.config.minted"));
    assert!(
        config.contains("\\xdef\\minted@executable@version{\\detokenize{"),
        "{config}"
    );
    assert!(
        config.contains("\\xdef\\minted@config@timestamp{\\detokenize{20241102175424}}"),
        "{config}"
    );
    assert!(
        config.contains("\\xdef\\minted@config@cachepath{\\detokenize{_minted}}"),
        "{config}"
    );

    assert_eq!(
        folder.run(&format!(
            "latexminted cleanconfig --timestamp 20241102175424 {hash}"
        )),
        Some(0)
    );
    assert_eq!(folder.text(&format!("_{hash}.config.minted")), "(missing)");
    assert_eq!(folder.text(&format!("_{hash}.data.minted")), "(missing)");

    folder
        .files
        .insert(format!("_{hash}.data.minted"), b"{}".to_vec());
    assert_eq!(
        folder.run(&format!("latexminted cleantemp {hash}")),
        Some(0)
    );
    assert_eq!(folder.text(&format!("_{hash}.data.minted")), "(missing)");

    folder
        .files
        .insert(format!("_{hash}.data.minted"), b"{}".to_vec());
    folder
        .files
        .insert(format!("_{hash}.config.minted"), b"".to_vec());
    assert_eq!(folder.run(&format!("latexminted clean {hash}")), Some(0));
    assert_eq!(folder.text(&format!("_{hash}.data.minted")), "(missing)");
    assert_eq!(folder.text(&format!("_{hash}.config.minted")), "(missing)");
}

#[test]
fn dispatches_latexminted_highlight_styledef_and_batch() {
    let hash = "098F6BCD4621D373CADE4E832627B4F6";
    let mut folder = Folder::default();
    assert_eq!(
        folder.run(&format!("latexminted highlight {hash}")),
        Some(1)
    );

    // Highlight with fallback then cached Pygments result.
    let data = serde_json::json!({
        "command": "highlight",
        "lexer": "python",
        "filename": "code.py",
        "output": "out.highlight.minted",
        "commandprefix": "PYG",
    })
    .to_string();
    folder
        .files
        .insert(format!("_{hash}.data.minted"), data.into_bytes());
    folder.files.insert("code.py".into(), b"x = 1\n".to_vec());
    assert_eq!(
        folder.run(&format!(
            "latexminted highlight --timestamp=123 --debug {hash}"
        )),
        Some(0)
    );
    assert!(
        folder
            .text("out.highlight.minted")
            .contains("\\begin{Verbatim}")
    );
    assert_eq!(folder.jobs.len(), 1);
    let (result_key, job_json) = folder.jobs.iter().next().unwrap();
    let job: serde_json::Value = serde_json::from_str(job_json).unwrap();
    assert_eq!(job["kind"], "latexminted");
    assert_eq!(job["command"], "highlight");
    assert_eq!(job["files"]["code.py"], "x = 1\n");

    let cached = b"0\n{\"out.highlight.minted\":\"coloured\"}".to_vec();
    folder.files.insert(result_key.clone(), cached);
    folder.jobs.clear();
    assert_eq!(
        folder.run(&format!(
            "latexminted highlight --timestamp=123 --debug {hash}"
        )),
        Some(0)
    );
    assert_eq!(folder.text("out.highlight.minted"), "coloured");
    assert!(folder.jobs.is_empty());

    // Styledef fallback.
    let style_data = serde_json::json!({
        "command": "styledef",
        "style": "default",
        "output": "default.style.minted",
        "commandprefix": "PYG",
    })
    .to_string();
    folder
        .files
        .insert(format!("_{hash}.data.minted"), style_data.into_bytes());
    assert_eq!(folder.run(&format!("latexminted styledef {hash}")), Some(0));
    assert!(
        folder
            .text("default.style.minted")
            .contains("\\def\\PYG#1#2{#2}")
    );

    // Batch job with failure result.
    let batch_data = serde_json::json!({
        "command": "batch",
        "requests": [],
    })
    .to_string();
    folder
        .files
        .insert(format!("_{hash}.data.minted"), batch_data.into_bytes());
    assert_eq!(
        folder.run(&format!("latexminted batch --minted-version=3.8.0 {hash}")),
        Some(0)
    );
    let batch_key = folder
        .jobs
        .keys()
        .find(|k| {
            serde_json::from_str::<serde_json::Value>(&folder.jobs[*k]).unwrap()["command"]
                == "batch"
        })
        .unwrap()
        .clone();
    folder.files.insert(batch_key, failure("missing lexer"));
    assert_eq!(
        folder.run(&format!("latexminted batch --minted-version=3.8.0 {hash}")),
        Some(1)
    );
}

#[test]
fn refuses_invalid_latexminted_calls() {
    let mut folder = Folder::default();
    for command in [
        "latexminted",
        "latexminted unknown ABC",
        "latexminted config",
        "latexminted config ../evil",
        "latexminted config a/b",
        "latexminted config --unknown ABC",
        "latexminted config --timestamp",
        "latexminted config A B",
    ] {
        assert_eq!(folder.run(command), None, "{command}");
    }
}
