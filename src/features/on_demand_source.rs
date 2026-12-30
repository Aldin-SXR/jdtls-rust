//! Workspace sources of class files whose module is not imported yet
//! (`java.import.mode: ondemand`).

use std::path::Path;

use tower_lsp::lsp_types::{Location, Range, Url};

use crate::project::on_demand::source_of;

/// `JDTUtils.findOnDemandSource(classFile, resolveRange)`.
pub fn source_location(root: &str, package: &str, class_file: &str, resolve_range: bool) -> Option<Location> {
    let path = source_of(Path::new(root), package, class_file)?;
    let uri = Url::from_file_path(&path).ok()?;
    let range = resolve_range.then(|| type_range(&path, class_file)).flatten().unwrap_or_default();
    Some(Location { uri, range })
}

/// `JDTUtils.resolveTypeRange`: the name of the type the class file declares.
fn type_range(path: &Path, class_file: &str) -> Option<Range> {
    use crate::features::java_model::{Member, TypeDecl};
    fn find<'a>(types: &[&'a TypeDecl], name: &str) -> Option<&'a TypeDecl> {
        types.iter().copied().find_map(|t| {
            let nested: Vec<&TypeDecl> = t.members.iter().filter_map(|m| if let Member::Type(t) = m { Some(t) } else { None }).collect();
            if t.name == name { Some(t) } else { find(&nested, name) }
        })
    }
    let text = std::fs::read_to_string(path).ok()?;
    let unit = crate::features::java_model::parse(&text);
    let name = class_file.trim_end_matches(".class").rsplit('$').next()?;
    let (start, end) = find(&unit.types.iter().collect::<Vec<_>>(), name)?.name_range;
    Some(crate::features::scanner::LineIndex::new(&text).range(&text, start, end))
}
