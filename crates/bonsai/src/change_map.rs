//! Where a change landed: its files grouped by folder, weighted by lines
//! changed, so a big commit or comparison can be read at a glance.

/// One folder's share of a change.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FolderShare {
    /// The folder, such as `crates/bonsai/src`; empty for the top level.
    /// `None` for the rest, grouped together.
    pub folder: Option<String>,
    /// The share's files, as indices into the list given to [`change_map`].
    pub files: Vec<usize>,
    /// Lines added and removed; a file with none (binary, renamed) counts
    /// one.
    pub weight: usize,
}

/// The most folders shown before the rest are grouped.
const MOST: usize = 6;

/// The folder `path` is in, `depth` levels down; files higher up are in
/// their own folder.
fn folder_at(path: &str, depth: usize) -> String {
    let parts: Vec<&str> = path.split('/').collect();
    let folders = &parts[..parts.len().saturating_sub(1)];
    folders[..folders.len().min(depth)].join("/")
}

/// `members` (indices into `files`) grouped by their folder `depth` levels
/// down.
fn group(files: &[(&str, usize)], members: &[usize], depth: usize) -> Vec<FolderShare> {
    let mut shares: Vec<FolderShare> = Vec::new();
    for &ix in members {
        let (path, weight) = files[ix];
        let folder = folder_at(path, depth);
        match shares
            .iter_mut()
            .find(|share| share.folder.as_deref() == Some(folder.as_str()))
        {
            Some(share) => {
                share.files.push(ix);
                share.weight += weight;
            }
            None => shares.push(FolderShare {
                folder: Some(folder),
                files: vec![ix],
                weight,
            }),
        }
    }
    shares
}

/// `files` (path, lines changed) by folder, largest first. Starts at the
/// top folders, then opens up a folder holding most of the change, such
/// as `crates/`, while that splits it, so the map says something. Empty
/// when the change is all in one folder or has fewer than `min_files`
/// files.
#[must_use]
pub fn change_map(files: &[(String, usize)], min_files: usize) -> Vec<FolderShare> {
    if files.len() < min_files {
        return Vec::new();
    }
    let weighted: Vec<(&str, usize)> = files
        .iter()
        .map(|(path, lines)| (path.as_str(), (*lines).max(1)))
        .collect();
    let total: usize = weighted.iter().map(|(_, weight)| weight).sum();
    let all: Vec<usize> = (0..weighted.len()).collect();
    // Each share with the depth it was grouped at.
    let mut shares: Vec<(FolderShare, usize)> = group(&weighted, &all, 1)
        .into_iter()
        .map(|share| (share, 1))
        .collect();
    loop {
        shares.sort_by(|(a, _), (b, _)| b.weight.cmp(&a.weight).then(a.folder.cmp(&b.folder)));
        let (largest, depth) = shares[0].clone();
        // Open only a folder with most of the change (60%), or all of it.
        if shares.len() > 1 && largest.weight * 5 < total * 3 {
            break;
        }
        let split = group(&weighted, &largest.files, depth + 1);
        // Files right in the folder: nothing further down to open.
        if split.len() == 1 && split[0].folder == largest.folder {
            break;
        }
        if split.len() > 1 && shares.len() - 1 + split.len() > MOST {
            break;
        }
        shares.remove(0);
        shares.extend(split.into_iter().map(|share| (share, depth + 1)));
    }
    let mut shares: Vec<FolderShare> = shares.into_iter().map(|(share, _)| share).collect();
    if shares.len() < 2 {
        return Vec::new();
    }
    if shares.len() > MOST {
        let rest = shares.split_off(MOST - 1);
        shares.push(FolderShare {
            folder: None,
            files: rest.iter().flat_map(|share| share.files.clone()).collect(),
            weight: rest.iter().map(|share| share.weight).sum(),
        });
    }
    shares
}

#[cfg(test)]
mod tests {
    use super::*;

    fn files(list: &[(&str, usize)]) -> Vec<(String, usize)> {
        list.iter().map(|(p, n)| ((*p).to_owned(), *n)).collect()
    }

    fn folders(map: &[FolderShare]) -> Vec<Option<&str>> {
        map.iter().map(|share| share.folder.as_deref()).collect()
    }

    #[test]
    fn goes_past_a_shared_prefix_and_weighs_by_lines() {
        let map = change_map(
            &files(&[
                ("crates/git/src/a.rs", 100),
                ("crates/git/src/b.rs", 20),
                ("crates/app/src/c.rs", 30),
                ("crates/app/d.rs", 0),
            ]),
            2,
        );
        assert_eq!(
            map,
            vec![
                FolderShare {
                    folder: Some("crates/git/src".into()),
                    files: vec![0, 1],
                    weight: 120
                },
                FolderShare {
                    folder: Some("crates/app".into()),
                    files: vec![2, 3],
                    weight: 31
                },
            ]
        );
    }

    #[test]
    fn groups_the_rest_and_the_top_level() {
        let map = change_map(
            &files(&[
                ("README.md", 5),
                ("a/1", 9),
                ("b/1", 8),
                ("c/1", 7),
                ("d/1", 6),
                ("e/1", 1),
                ("f/1", 1),
            ]),
            2,
        );
        assert_eq!(
            folders(&map),
            vec![Some("a"), Some("b"), Some("c"), Some("d"), Some(""), None]
        );
        assert_eq!(map[4].files, vec![0]);
        assert_eq!(map[5].files, vec![5, 6]);
    }

    #[test]
    fn says_nothing_for_one_folder_or_few_files() {
        assert_eq!(
            change_map(&files(&[("src/a", 1), ("src/b", 2)]), 2).len(),
            0
        );
        assert_eq!(change_map(&files(&[("a/x", 1), ("b/y", 2)]), 6).len(), 0);
        assert_eq!(change_map(&files(&[("x", 1), ("y", 2)]), 2).len(), 0);
    }

    #[test]
    fn opens_a_folder_that_holds_most_of_the_change() {
        let map = change_map(
            &files(&[
                ("crates/git/src/log.rs", 56),
                ("crates/git/src/diff.rs", 56),
                ("crates/git/Cargo.toml", 1),
                ("crates/app/src/views/history.rs", 22),
                ("docs/guide.md", 6),
                ("README.md", 2),
            ]),
            2,
        );
        assert_eq!(
            folders(&map),
            vec![
                Some("crates/git/src"),
                Some("crates/app"),
                Some("docs"),
                Some(""),
                Some("crates/git"),
            ]
        );
        // The folder's own file stays apart from its subfolder's.
        assert_eq!(map[4].files, vec![2]);
    }

    #[test]
    fn opens_a_lone_folder_down_to_where_it_splits() {
        let map = change_map(
            &files(&[("src/ui/a.rs", 5), ("src/ui/b.rs", 5), ("src/git/c.rs", 5)]),
            2,
        );
        assert_eq!(folders(&map), vec![Some("src/ui"), Some("src/git")]);
    }
}
