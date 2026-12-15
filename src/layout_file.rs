use crate::proto::Edge;
use std::fs;
use std::io::{self, ErrorKind, Write};
use std::path::{Path, PathBuf};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Config {
    pub edge: Edge,
    // Positive when the peer's top is below this desktop's top.
    pub peer_top_mm: i32,
}

fn default_path() -> io::Result<PathBuf> {
    let home = std::env::var_os("HOME")
        .map(PathBuf::from)
        .filter(|home| home.is_absolute())
        .ok_or_else(|| io::Error::other("set HOME or supply --layout-file PATH"))?;
    Ok(home.join("Library/Application Support/kopru/layout.toml"))
}

// L1 has two flat TOML keys. Neither supported value can contain a '#'.
fn parse(text: &str) -> io::Result<Config> {
    let mut edge = None;
    let mut peer_top_mm = None;
    for (i, line) in text.lines().enumerate() {
        let line = line.split('#').next().unwrap_or_default().trim();
        if line.is_empty() {
            continue;
        }
        let invalid = |message: &str| {
            io::Error::new(ErrorKind::InvalidData, format!("line {}: {message}", i + 1))
        };
        let (key, value) = line
            .split_once('=')
            .ok_or_else(|| invalid("expected key = value"))?;
        let value = value.trim();
        match key.trim() {
            "edge" if edge.is_none() => {
                edge = Some(match value {
                    "\"left\"" | "'left'" => Edge::Left,
                    "\"right\"" | "'right'" => Edge::Right,
                    _ => return Err(invalid("edge must be \"left\" or \"right\"")),
                });
            }
            "peer_top_mm" if peer_top_mm.is_none() => {
                let digits = value.strip_prefix(['+', '-']).unwrap_or(value);
                let offset = value
                    .parse::<i32>()
                    .ok()
                    .filter(|n| *n != i32::MIN && !(digits.len() > 1 && digits.starts_with('0')))
                    .ok_or_else(|| invalid("peer_top_mm must be a signed decimal integer"))?;
                peer_top_mm = Some(offset);
            }
            "edge" | "peer_top_mm" => return Err(invalid("duplicate layout key")),
            _ => return Err(invalid("unknown layout key")),
        }
    }
    match (edge, peer_top_mm) {
        (Some(edge), Some(peer_top_mm)) => Ok(Config { edge, peer_top_mm }),
        _ => Err(io::Error::new(
            ErrorKind::InvalidData,
            "layout needs edge and peer_top_mm",
        )),
    }
}

fn create(path: &Path, edge: Edge) -> io::Result<()> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }
    let side = match edge {
        Edge::Left => "left",
        Edge::Right => "right",
    };
    // Never truncate a hand-edited layout, even on concurrent first launches.
    let mut file = fs::File::create_new(path)?;
    writeln!(
        file,
        "edge = \"{side}\"\npeer_top_mm = 0  # Positive moves the peer down. Use the opposite sign on the other Mac."
    )
}

pub fn load(edge: Option<Edge>, path: Option<PathBuf>) -> io::Result<Config> {
    let path = match path {
        Some(path) => path,
        None => default_path()?,
    };
    let saved = fs::read_to_string(&path).and_then(|text| parse(&text));
    let Some(edge) = edge else {
        return saved.map_err(|error| {
            io::Error::new(
                error.kind(),
                format!("layout: {error}. Use --edge left|right for a top-aligned layout"),
            )
        });
    };
    let config = Config {
        edge,
        peer_top_mm: 0,
    };
    match saved {
        Err(error) if error.kind() == ErrorKind::NotFound => create(&path, edge)?,
        Err(error) => {
            eprintln!("layout: --edge overrides unreadable layout ({error}) for this run")
        }
        Ok(existing) if existing != config => {
            eprintln!("layout: --edge overrides saved placement for this run only");
        }
        _ => {}
    }
    Ok(config)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn signed_offsets_and_comments() {
        for (text, expected) in [("+35", 35), ("0", 0), ("-85", -85)] {
            let file = format!("# Office\r\npeer_top_mm={text} # vertical\r\nedge='right'\n");
            let config = parse(&file).unwrap();
            assert_eq!(config.edge, Edge::Right);
            assert_eq!(config.peer_top_mm, expected);
        }
    }

    #[test]
    fn invalid_layouts_are_rejected() {
        for file in [
            "edge = 'left'",
            "peer_top_mm = 0",
            "edge = left\npeer_top_mm = 0",
            "edge = 'top'\npeer_top_mm = 0",
            "edge = 'left'\npeer_top_mm = 0\nedge = 'right'",
            "edge = 'left'\npeer_top_mm = 0\nunknown = 0",
            "edge = 'right'\npeer_top_mm = 2.5",
            "edge = 'right'\npeer_top_mm = 01",
            "edge = 'right'\npeer_top_mm = -2147483648",
        ] {
            assert_eq!(parse(file).unwrap_err().kind(), ErrorKind::InvalidData);
        }
    }

    #[test]
    fn shortcut_creates_missing_layout_and_preserves_edits() -> io::Result<()> {
        let dir = PathBuf::from("target").join(format!("layout-test-{}", std::process::id()));
        fs::create_dir(&dir)?;
        let path = dir.join("config/layout.toml");
        let read = |edge| load(edge, Some(path.clone()));
        assert_eq!(read(None).unwrap_err().kind(), ErrorKind::NotFound);
        let first = read(Some(Edge::Left))?;
        assert_eq!(read(None)?, first);
        let custom = "edge = \"right\"\npeer_top_mm = -40\n";
        fs::write(&path, custom)?;
        assert_eq!(read(Some(Edge::Left))?, first);
        assert_eq!(fs::read_to_string(&path)?, custom);
        assert_eq!(read(None)?.peer_top_mm, -40);
        fs::remove_file(path)?;
        fs::remove_dir(dir.join("config"))?;
        fs::remove_dir(dir)
    }
}
