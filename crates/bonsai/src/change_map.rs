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

/// The most shares shown before the rest are grouped.
const MAX_SHARES: usize = 6;

/// The folder `path` is in, `depth` levels down; files higher up are in
/// their own folder.
fn folder_at(path: &str, depth: usize) -> &str {
    let Some(end) = path.rfind('/') else {
        return "";
    };
    let folders = &path[..end];
    folders
        .match_indices('/')
        .nth(depth.saturating_sub(1))
        .map_or(folders, |(at, _)| &folders[..at])
}

/// `members` (indices into `files`) grouped by their folder `depth` levels
/// down.
fn group(files: &[(&str, usize)], members: &[usize], depth: usize) -> Vec<FolderShare> {
    let mut shares: Vec<FolderShare> = Vec::new();
    let mut by_folder: std::collections::HashMap<&str, usize> = std::collections::HashMap::new();
    for &ix in members {
        let (path, weight) = files[ix];
        let folder = folder_at(path, depth);
        let at = *by_folder.entry(folder).or_insert_with(|| {
            shares.push(FolderShare {
                folder: Some(folder.to_owned()),
                files: Vec::new(),
                weight: 0,
            });
            shares.len() - 1
        });
        shares[at].files.push(ix);
        shares[at].weight += weight;
    }
    shares
}

/// `files` (path, lines changed) by folder, largest first. Starts at the
/// top folders, then opens up big folders, such as `crates/`, so the map
/// says something: one holding half the change or more always, and one
/// holding a quarter while the map stays small. Empty when the change has
/// fewer than `min_files` files or can't be split.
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
    // Each share with the depth it was grouped at, and whether it can't be
    // opened further.
    let mut shares: Vec<(FolderShare, usize, bool)> = group(&weighted, &all, 1)
        .into_iter()
        .map(|share| (share, 1, false))
        .collect();
    loop {
        shares.sort_by(|(a, ..), (b, ..)| b.weight.cmp(&a.weight).then(a.folder.cmp(&b.folder)));
        let Some(at) = shares.iter().position(|(.., done)| !done) else {
            break;
        };
        let (largest, depth, _) = shares[at].clone();
        let split = group(&weighted, &largest.files, depth + 1);
        // Files right in the folder: nothing further down to open.
        if split.len() == 1 && split[0].folder == largest.folder {
            shares[at].2 = true;
            continue;
        }
        // Going one folder down is free when only one is there.
        let free = split.len() == 1;
        let dominant = shares.len() == 1 || largest.weight * 2 >= total;
        let fits = shares.len() - 1 + split.len() <= MAX_SHARES;
        if !(free || dominant || (fits && largest.weight * 4 >= total)) {
            break;
        }
        // Opening it would bury most of it in "Other Folders", unless it
        // is nearly all of the change, which then says nothing.
        let nearly_all = largest.weight * 10 >= total * 9;
        if !free && !fits && !nearly_all && rest_outweighs(&shares, at, &split) {
            shares[at].2 = true;
            continue;
        }
        shares.remove(at);
        shares.extend(split.into_iter().map(|share| (share, depth + 1, false)));
    }
    let mut shares: Vec<FolderShare> = shares.into_iter().map(|(share, ..)| share).collect();
    if shares.len() < 2 {
        return Vec::new();
    }
    // Fold the rest, unless that is a single share.
    if shares.len() > MAX_SHARES + 1 {
        let rest = shares.split_off(MAX_SHARES - 1);
        shares.push(FolderShare {
            folder: None,
            files: rest.iter().flat_map(|share| share.files.clone()).collect(),
            weight: rest.iter().map(|share| share.weight).sum(),
        });
    }
    shares
}

/// Whether, with share `at` replaced by `split`, the folded rest would
/// outweigh the largest share shown.
fn rest_outweighs(shares: &[(FolderShare, usize, bool)], at: usize, split: &[FolderShare]) -> bool {
    let mut weights: Vec<usize> = shares
        .iter()
        .enumerate()
        .filter(|(ix, _)| *ix != at)
        .map(|(_, (share, ..))| share.weight)
        .chain(split.iter().map(|share| share.weight))
        .collect();
    if weights.len() <= MAX_SHARES + 1 {
        return false;
    }
    weights.sort_unstable_by(|a, b| b.cmp(a));
    let rest: usize = weights[MAX_SHARES - 1..].iter().sum();
    rest > weights[0]
}

/// Whole percentages of `weights` that add up to 100 (largest remainder).
#[must_use]
pub fn percentages(weights: &[usize]) -> Vec<usize> {
    let total: usize = weights.iter().sum();
    if total == 0 {
        return vec![0; weights.len()];
    }
    let mut percents: Vec<usize> = weights.iter().map(|w| w * 100 / total).collect();
    let mut order: Vec<usize> = (0..weights.len()).collect();
    order.sort_by_key(|&ix| std::cmp::Reverse(weights[ix] * 100 % total));
    let short = 100 - percents.iter().sum::<usize>();
    for &ix in order.iter().take(short) {
        percents[ix] += 1;
    }
    // Never 100% beside another share.
    if weights.iter().filter(|w| **w > 0).count() > 1 {
        for percent in &mut percents {
            *percent = (*percent).min(99);
        }
    }
    percents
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
                ("g/1", 1),
            ]),
            2,
        );
        assert_eq!(
            folders(&map),
            vec![Some("a"), Some("b"), Some("c"), Some("d"), Some(""), None]
        );
        assert_eq!(map[4].files, vec![0]);
        assert_eq!(map[5].files, vec![5, 6, 7]);
        // A single share past the limit is shown, not folded.
        let map = change_map(
            &files(&[
                ("a/1", 9),
                ("b/1", 8),
                ("c/1", 7),
                ("d/1", 6),
                ("e/1", 5),
                ("f/1", 4),
                ("g/1", 3),
            ]),
            2,
        );
        assert_eq!(map.len(), 7);
        assert!(map.iter().all(|share| share.folder.is_some()));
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
                Some("crates/app/src/views"),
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

    #[test]
    fn opens_a_dominant_folder_even_past_the_limit() {
        let mut list: Vec<(String, usize)> = ["a", "b", "c", "d", "e", "f", "g", "h"]
            .iter()
            .map(|name| (format!("src/{name}/x.rs"), 10))
            .collect();
        list.push(("README.md".to_owned(), 1));
        let map = change_map(&list, 2);
        assert_eq!(map.len(), 6);
        assert_eq!(map[0].folder.as_deref(), Some("src/a"));
        assert_eq!(map[5].folder, None);
        assert_eq!(map[5].files.len(), 4);
    }

    #[test]
    fn opens_past_a_big_share_that_cant_split() {
        let map = change_map(
            &files(&[
                ("Cargo.lock", 500),
                ("crates/git/a.rs", 100),
                ("crates/app/b.rs", 90),
                ("docs/c.md", 5),
            ]),
            2,
        );
        assert_eq!(
            folders(&map),
            vec![
                Some(""),
                Some("crates/git"),
                Some("crates/app"),
                Some("docs")
            ]
        );
    }

    #[test]
    fn percentages_add_up() {
        assert_eq!(
            percentages(&[790, 160, 30, 20, 10]).iter().sum::<usize>(),
            100
        );
        assert_eq!(percentages(&[1, 1, 1]), vec![34, 33, 33]);
        assert_eq!(percentages(&[1000, 1]), vec![99, 0]);
    }

    #[test]
    fn keeps_a_big_folder_closed_when_its_parts_would_go_in_the_rest() {
        let mut list: Vec<(String, usize)> = (0..20)
            .map(|ix| (format!("src/m{ix:02}/x.rs"), 3))
            .collect();
        list.push(("docs/a.md".to_owned(), 40));
        let map = change_map(&list, 2);
        assert_eq!(
            map.iter()
                .map(|share| share.folder.as_deref())
                .collect::<Vec<_>>(),
            vec![Some("src"), Some("docs")]
        );
    }
}
