//! The settings of `yhub`: the options of the command line and the keys of the configuration
//! file (docs/hub-config-design.md). A key and its option have one function.

use std::collections::HashSet;
use std::path::{Path, PathBuf};

use ydb::{DatastoreSpec, HubOptions, Node, OwnerSpec, SchemaSpec};

#[derive(Default)]
pub struct Settings {
    pub hub: HubOptions,
    pub listen: Vec<String>,
    /// Where to find the modules that a schema imports.
    pub search: Vec<PathBuf>,
    pub daemon: bool,
    pub verbose: u8,
    pub pid_file: Option<PathBuf>,
    pub log_file: Option<PathBuf>,
}

/// The settings that can have more than one value. The first one from the command line
/// replaces those of the file.
const LISTS: [&str; 4] = ["listen", "yang_path", "schemas", "datastores"];

impl Settings {
    /// The settings of the file `config`, then those of `options`, which are keys with their
    /// values.
    pub fn read(config: Option<&str>, options: &[(&str, String)]) -> Result<Settings, String> {
        let mut s = Settings::default();
        s.hub.datastores.clear();
        if let Some(file) = config {
            s.read_file(Path::new(file))
                .map_err(|e| format!("`{file}`: {e}"))?;
        }
        let mut seen = HashSet::new();
        for (key, value) in options {
            if LISTS.contains(key) && seen.insert(*key) {
                s.clear(key);
            }
            match *key {
                "schemas" => s.hub.schemas.push(parse_schema(value)?),
                "datastores" => s.hub.datastores.push(parse_datastore(value)?),
                key => s.set(key, value, Path::new(""))?,
            }
        }
        if s.hub.datastores.is_empty() {
            s.hub.datastores = HubOptions::default().datastores;
        }
        if s.listen.is_empty() {
            s.listen.push("unix-abstract://yhub".into());
        }
        for schema in &mut s.hub.schemas {
            schema.search = s.search.clone();
        }
        Ok(s)
    }

    fn clear(&mut self, key: &str) {
        match key {
            "listen" => self.listen.clear(),
            "yang_path" => self.search.clear(),
            "schemas" => self.hub.schemas.clear(),
            _ => self.hub.datastores.clear(),
        }
    }

    /// Set `key` to the text `value`, or add it. A relative path starts at `base`.
    fn set(&mut self, key: &str, value: &str, base: &Path) -> Result<(), String> {
        let num = || {
            let n = value.parse::<u64>();
            n.map_err(|_| format!("`{key}`: `{value}` is not a number"))
        };
        let o = &mut self.hub;
        match key {
            "listen" => self.listen.push(value.to_owned()),
            "yang_path" => self.search.push(base.join(value)),
            "id" => o.id = value.to_owned(),
            "lease_default" => o.lease_default_ms = num()?,
            "lease_min" => o.lease_min_ms = num()?,
            "lease_max" => o.lease_max_ms = num()?,
            "heartbeat" => o.heartbeat_ms = num()?,
            "refresh_min" => o.refresh_min_ms = num()?,
            "txn_timeout" => o.txn_timeout_ms = num()?,
            "owner_edit" => {
                let known = ydb::OwnerEdit::parse(value);
                o.owner_edit =
                    known.ok_or_else(|| format!("`{key}`: `{value}` is not accept or ask"))?
            }
            "ready_timeout" => o.ready_timeout_ms = num()?,
            "max_frame" => o.max_frame = num()? as usize,
            "io_threads" => o.io_threads = num()? as usize,
            "daemon" => {
                let yes = value.parse::<bool>();
                self.daemon = yes.map_err(|_| format!("`{key}`: `{value}` is not true or false"))?
            }
            "verbose" => self.verbose = num()?.min(2) as u8,
            "pid_file" => self.pid_file = Some(absolute(&base.join(value))?),
            "log_file" => self.log_file = Some(absolute(&base.join(value))?),
            _ => return Err(format!("unknown key `{key}`")),
        }
        Ok(())
    }

    fn read_file(&mut self, file: &Path) -> Result<(), String> {
        let text = std::fs::read_to_string(file).map_err(|e| e.to_string())?;
        let root = Node::from_yaml(&text).map_err(|e| e.to_string())?;
        let base = file.parent().unwrap_or(Path::new(""));
        for (key, node) in members(&root).ok_or("the file is not a mapping")? {
            let bad = |what: &str| format!("`{key}` is not {what}");
            match key.as_str() {
                "schemas" => {
                    for (name, files) in members(node).ok_or_else(|| bad("a mapping"))? {
                        let files = texts(files).filter(|f| !f.is_empty());
                        let files = files.ok_or(format!("schema `{name}` has no list of files"))?;
                        self.hub.schemas.push(SchemaSpec {
                            name,
                            files: files.iter().map(|f| base.join(f)).collect(),
                            search: Vec::new(),
                        });
                    }
                }
                "datastores" => {
                    for (name, keys) in members(node).ok_or_else(|| bad("a mapping"))? {
                        let mut d = DatastoreSpec::new(&name);
                        // a name without a value is a datastore with the default settings
                        let keys = match keys.is_empty() {
                            true => Vec::new(),
                            false => members(keys)
                                .ok_or(format!("datastore `{name}` is not a mapping"))?,
                        };
                        for (key, value) in keys {
                            let value = value.as_str().ok_or_else(|| bad_setting(&name, &key))?;
                            set_datastore(&mut d, &key, value)?;
                        }
                        self.hub.datastores.push(d);
                    }
                    let names = names_in_order(&text, "datastores");
                    let place = |d: &DatastoreSpec| names.iter().position(|n| *n == d.name);
                    self.hub.datastores.sort_by_key(place);
                }
                "owners" => {
                    let owners = node.is_seq().then(|| node.children());
                    for (_, owner) in owners.ok_or_else(|| bad("a list"))? {
                        self.hub.owners.push(owner_of(owner)?);
                    }
                }
                "storage" => {
                    for (datastore, name) in members(node).ok_or_else(|| bad("a mapping"))? {
                        let name = name.as_str().ok_or_else(|| bad("names of peers"))?;
                        self.hub.storage.insert(datastore, name.to_owned());
                    }
                }
                key if LISTS.contains(&key) => {
                    for value in texts(node).ok_or_else(|| bad("a list"))? {
                        self.set(key, value, base)?;
                    }
                }
                key => self.set(key, node.as_str().ok_or_else(|| bad("one value"))?, base)?,
            }
        }
        Ok(())
    }
}

/// The names in the mapping `key` of `text`, as the text has them. A `Node` sorts them, and
/// the first datastore is the default of `ypeer`.
fn names_in_order(text: &str, key: &str) -> Vec<String> {
    let documents = yaml_rust2::YamlLoader::load_from_str(text).unwrap_or_default();
    let mapping = documents.first().and_then(|d| d[key].as_hash());
    let names = mapping.into_iter().flat_map(|m| m.keys());
    names
        .filter_map(|n| n.as_str().map(str::to_owned))
        .collect()
}

/// An entry of the list `owners`.
fn owner_of(node: &Node) -> Result<OwnerSpec, String> {
    let mut o = OwnerSpec {
        group: String::new(),
        datastore: String::new(),
        paths: Vec::new(),
    };
    for (key, value) in members(node).ok_or("an entry of `owners` is not a mapping")? {
        let bad = || format!("`{key}` of `owners` has a wrong value");
        let text = || value.as_str().map(str::to_owned).ok_or_else(bad);
        match key.as_str() {
            "group" => o.group = text()?,
            "datastore" => o.datastore = text()?,
            "paths" => {
                let all = texts(value).ok_or_else(bad)?;
                o.paths = all.into_iter().map(str::to_owned).collect();
            }
            _ => return Err(format!("unknown key `{key}` in `owners`")),
        }
    }
    Ok(o)
}

/// The members of a mapping. `None`: `node` is another thing.
fn members(node: &Node) -> Option<Vec<(String, &Node)>> {
    let named = |(key, node): (ydb::Key<'_>, _)| match key {
        ydb::Key::Name(name) => Some((name.to_owned(), node)),
        _ => None,
    };
    match node.is_mapping() {
        true => node.children().map(named).collect(),
        false => None,
    }
}

/// The entries of a list of texts. `None`: `node` is another thing.
fn texts(node: &Node) -> Option<Vec<&str>> {
    match node.is_seq() {
        true => node.children().map(|(_, n)| n.as_str()).collect(),
        false => None,
    }
}

fn absolute(path: &Path) -> Result<PathBuf, String> {
    std::path::absolute(path).map_err(|e| format!("`{}`: {e}", path.display()))
}

fn bad_setting(datastore: &str, item: &str) -> String {
    format!("datastore `{datastore}`: bad setting `{item}`")
}

fn set_datastore(d: &mut DatastoreSpec, key: &str, v: &str) -> Result<(), String> {
    let text = Some(v.to_owned());
    match key {
        "schema" => d.schema = text,
        "validate" => d.validate = text,
        "content" => d.content = text,
        "config_from" => d.config_from = text,
        "message_defaults" => d.message_defaults = text,
        "commit_to" => d.commit_to = text,
        _ => return Err(bad_setting(&d.name, &format!("{key}={v}"))),
    }
    Ok(())
}

/// Read `NAME[:KEY=VALUE,...]` into a datastore setting.
fn parse_datastore(text: &str) -> Result<DatastoreSpec, String> {
    let (name, rest) = text.split_once(':').unwrap_or((text, ""));
    if name.is_empty() {
        return Err(format!("datastore `{text}` has no name"));
    }
    let mut d = DatastoreSpec::new(name);
    for item in rest.split(',').filter(|i| !i.is_empty()) {
        let (key, value) = item
            .split_once('=')
            .ok_or_else(|| bad_setting(name, item))?;
        set_datastore(&mut d, key, value)?;
    }
    Ok(d)
}

/// Read `NAME=FILE[,FILE]` into a schema setting.
fn parse_schema(text: &str) -> Result<SchemaSpec, String> {
    let (name, files) = text.split_once('=').unwrap_or((text, ""));
    let files: Vec<_> = files
        .split(',')
        .filter(|f| !f.is_empty())
        .map(Into::into)
        .collect();
    if name.is_empty() || files.is_empty() {
        return Err(format!("schema `{text}` is not NAME=FILE[,FILE]"));
    }
    Ok(SchemaSpec {
        name: name.to_owned(),
        files,
        search: Vec::new(),
    })
}

#[cfg(test)]
mod tests {
    use super::{parse_datastore, parse_schema};

    #[test]
    fn a_datastore_option_has_a_name_and_optional_settings() {
        let d = parse_datastore("main").unwrap();
        assert_eq!((d.name.as_str(), d.schema), ("main", None));
        // the registrations say who writes, not a setting (docs/write-rule-design.md)
        assert!(parse_datastore("running:write_permission=any").is_err());
        let d = parse_datastore("running:schema=device").unwrap();
        assert_eq!(d.name, "running");
        assert_eq!(d.schema.as_deref(), Some("device"));
        let d = parse_datastore("operational:content=all,config_from=running,message_defaults=add")
            .unwrap();
        assert_eq!(d.message_defaults.as_deref(), Some("add"));
        assert_eq!(d.content.as_deref(), Some("all"));
        assert_eq!(d.config_from.as_deref(), Some("running"));
        let d = parse_datastore("candidate:commit_to=running").unwrap();
        assert_eq!(d.commit_to.as_deref(), Some("running"));
    }

    #[test]
    fn a_bad_datastore_option_is_refused() {
        assert!(parse_datastore("").is_err());
        assert!(parse_datastore(":schema=x").is_err());
        assert!(parse_datastore("a:colour=red").is_err());
        assert!(parse_datastore("a:config_from").is_err());
        assert!(parse_datastore("a:schema").is_err());
    }

    #[test]
    fn a_schema_option_is_a_name_and_files() {
        let d = parse_datastore("a:schema=s,validate=full").unwrap();
        assert_eq!(d.validate.as_deref(), Some("full"));
        let s = parse_schema("device=a.yang,b.yang").unwrap();
        assert_eq!((s.name.as_str(), s.files.len()), ("device", 2));
        for bad in ["device", "=a.yang", "device="] {
            assert!(parse_schema(bad).is_err(), "{bad}");
        }
    }
}
