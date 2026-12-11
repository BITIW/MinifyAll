use anyhow::{bail, Context, Result};
use tree_sitter::{Node, Parser, Tree};

fn parse(parser: &mut Parser, data: &[u8]) -> Result<Tree> {
    let tree = parser
        .parse(data, None)
        .context("source parser produced no tree")?;
    if tree.root_node().has_error() {
        bail!("source parser rejected the input");
    }
    Ok(tree)
}

fn parser(kind: &str) -> Result<Parser> {
    let mut parser = Parser::new();
    let language = if kind == "lua" {
        tree_sitter_lua::LANGUAGE
    } else {
        tree_sitter_bash::LANGUAGE
    };
    parser.set_language(&language.into())?;
    Ok(parser)
}

pub fn check(kind: &str, data: &[u8]) -> Result<()> {
    parse(&mut parser(kind)?, data)?;
    Ok(())
}

// Keep strings, expansions and here-documents opaque. Only shorten horizontal
// whitespace between grammar tokens; line endings and comments stay intact.
fn tokens<'tree>(root: Node<'tree>, kind: &str) -> Vec<Node<'tree>> {
    let mut tokens = Vec::new();
    let mut stack = vec![root];
    while let Some(node) = stack.pop() {
        if node.child_count() == 0
            || node.kind() == "string"
            || (kind != "lua"
                && (node.kind().starts_with("heredoc")
                    || matches!(
                        node.kind(),
                        "raw_string"
                            | "ansi_c_string"
                            | "translated_string"
                            | "expansion"
                            | "simple_expansion"
                            | "command_substitution"
                            | "regex"
                    )))
        {
            tokens.push(node);
        } else {
            for i in (0..node.child_count()).rev() {
                stack.extend(node.child(i as u32));
            }
        }
    }
    tokens
}

pub fn compact(kind: &str, data: &[u8]) -> Result<Vec<u8>> {
    let mut parser = parser(kind)?;
    let tree = parse(&mut parser, data)?;
    let original = tokens(tree.root_node(), kind);
    let mut out = Vec::with_capacity(data.len());
    let mut end = 0;
    for node in &original {
        let gap = &data[end..node.start_byte()];
        if gap.len() > 1 && gap.iter().all(|b| matches!(b, b' ' | b'\t')) {
            out.push(b' ');
        } else {
            out.extend_from_slice(gap);
        }
        out.extend_from_slice(&data[node.byte_range()]);
        end = node.end_byte();
    }
    out.extend_from_slice(&data[end..]);
    if out.len() == data.len() {
        return Ok(out);
    }
    let Ok(result) = parse(&mut parser, &out) else {
        return Ok(data.to_vec());
    };
    let updated = tokens(result.root_node(), kind);
    if tree.root_node().to_sexp() == result.root_node().to_sexp()
        && original
            .iter()
            .map(|n| &data[n.byte_range()])
            .eq(updated.iter().map(|n| &out[n.byte_range()]))
    {
        Ok(out)
    } else {
        Ok(data.to_vec())
    }
}
