use std::fs::File;
use std::io::Read;
use std::path::Path;

use reqwest::Url;
use serde::Deserialize;
use serde_json::{Value, json};

const DOCS_ROOT: &str = "src/content/docs";
const CONFIG_LIMIT: u64 = 256 * 1024;
const FRONTMATTER_LIMIT: usize = 64 * 1024;

pub(super) struct StarlightSite {
    base: Url,
}

impl StarlightSite {
    pub(super) fn detect(root: &Path) -> Option<Self> {
        if !root.join(DOCS_ROOT).is_dir() {
            return None;
        }
        let package: Value =
            serde_json::from_str(&read_config(&root.join("package.json"))?).ok()?;
        if ["dependencies", "devDependencies"]
            .iter()
            .all(|key| package[key]["@astrojs/starlight"].as_str().is_none())
        {
            return None;
        }
        let config = ["astro.config.mjs", "astro.config.ts", "astro.config.js"]
            .iter()
            .find_map(|name| read_config(&root.join(name)))?;
        Some(Self {
            base: site_base(&config)?,
        })
    }

    pub(super) fn page(&self, relative: &Path, content: &str) -> Option<StarlightPage> {
        StarlightPage::read(relative.strip_prefix(DOCS_ROOT).ok()?, content, &self.base)
    }
}

fn read_config(path: &Path) -> Option<String> {
    if !path.symlink_metadata().ok()?.is_file() {
        return None;
    }
    let mut text = String::new();
    File::open(path)
        .ok()?
        .take(CONFIG_LIMIT + 1)
        .read_to_string(&mut text)
        .ok()?;
    (text.len() as u64 <= CONFIG_LIMIT).then_some(text)
}

// Read static site settings without running code from a source checkout.
// The supported shape is a multiline defineConfig object with literal fields.
fn site_base(config: &str) -> Option<Url> {
    let (_, body) = config.split_once("export default defineConfig({")?;
    let mut lines = body.lines().filter(|line| !line.trim().is_empty());
    let first = lines.next()?;
    let indent = first.len() - first.trim_start().len();
    if indent == 0 {
        return None;
    }
    let mut site = None;
    let mut base = None;
    for line in std::iter::once(first).chain(lines) {
        let field = line.trim_start();
        if line.len() - field.len() < indent && !field.starts_with("//") {
            break;
        }
        if line.len() - field.len() != indent {
            continue;
        }
        if let Some(value) = field.strip_prefix("site:") {
            site = Some(literal(value)?);
        }
        if let Some(value) = field.strip_prefix("base:") {
            base = Some(literal(value)?);
        }
    }
    let mut url = Url::parse(site?).ok()?;
    if !matches!(url.scheme(), "http" | "https")
        || url.host().is_none()
        || !url.username().is_empty()
        || url.password().is_some()
        || url.query().is_some()
        || url.fragment().is_some()
    {
        return None;
    }
    if let Some(base) = base {
        if !base.starts_with('/') || base.starts_with("//") || base.contains(['?', '#', '\\']) {
            return None;
        }
        url.set_path(base);
    }
    if !url.path().ends_with('/') {
        url.path_segments_mut().ok()?.push("");
    }
    Some(url)
}

fn literal(value: &str) -> Option<&str> {
    let value = value.trim().trim_end_matches(',').trim_end();
    let quote = value.chars().next()?;
    if !matches!(quote, '\'' | '"') {
        return None;
    }
    let value = value.strip_prefix(quote)?.strip_suffix(quote)?;
    (!value.contains([quote, '\\'])).then_some(value)
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Frontmatter {
    title: String,
    description: Option<String>,
    owner: Option<String>,
    last_reviewed: Option<String>,
    sidebar: Option<Value>,
    slug: Option<String>,
}

pub(super) struct StarlightPage {
    pub(super) title: String,
    pub(super) url: Url,
    pub(super) metadata: Value,
}

impl StarlightPage {
    fn read(path: &Path, content: &str, base: &Url) -> Option<Self> {
        if !matches!(path.extension()?.to_str()?, "md" | "mdx")
            || path.file_name()?.to_str()?.starts_with('_')
        {
            return None;
        }
        let header = content.trim_start_matches('\u{feff}');
        let (opening, header) = header.split_once('\n')?;
        if opening.trim_end() != "---" {
            return None;
        }
        let end = header
            .split_inclusive('\n')
            .scan(0, |offset, line| {
                let start = *offset;
                *offset += line.len();
                (*offset <= FRONTMATTER_LIMIT).then_some((start, line))
            })
            .find(|(_, line)| line.trim_end() == "---")?
            .0;
        let fields: Frontmatter = yaml_serde::from_str(&header[..end]).ok()?;
        if fields.title.trim().is_empty() {
            return None;
        }
        let slug = match fields.slug {
            Some(slug) if slug.is_empty() => default_slug(path)?,
            Some(slug) => slug,
            None => default_slug(path)?,
        };
        let mut url = base.clone();
        if !slug.is_empty() {
            let mut segments = url.path_segments_mut().ok()?;
            segments.pop_if_empty();
            for segment in slug.split('/') {
                if matches!(segment, "" | "." | "..") || segment.contains(['\\', '%', '?', '#']) {
                    return None;
                }
                segments.push(segment);
            }
            segments.push("");
        }
        Some(Self {
            title: fields.title,
            url,
            metadata: json!({
                "description": fields.description,
                "owner": fields.owner,
                "lastReviewed": fields.last_reviewed,
                "sidebar": fields.sidebar,
                "slug": slug,
            }),
        })
    }
}

fn default_slug(path: &Path) -> Option<String> {
    let stem = path.with_extension("");
    let mut segments = stem
        .iter()
        .map(|segment| Some(github_slugger::slug(segment.to_str()?)))
        .collect::<Option<Vec<_>>>()?;
    if segments.last().is_some_and(|segment| segment == "index") {
        segments.pop();
    }
    Some(segments.join("/"))
}

#[cfg(test)]
mod tests {
    use std::path::Path;

    use reqwest::Url;
    use serde_json::json;

    use super::{StarlightPage, site_base};

    #[test]
    fn reads_starlight_frontmatter_and_nested_index_url() {
        let base = Url::parse("https://docs.example.com/docs/").unwrap();
        let content = "\u{feff}---\r\n\
            title: 'Release notes: next'\r\n\
            description: >-\r\n  What changed\r\n  in this release\r\n\
            owner: docs-team\r\nlastReviewed: 2026-11-22\r\n\
            sidebar:\r\n  order: 4\r\n---\r\n# Notes\r\n";
        let page = StarlightPage::read(Path::new("Guides/Index.mdx"), content, &base).unwrap();
        assert_eq!(page.title, "Release notes: next");
        assert_eq!(page.url.as_str(), "https://docs.example.com/docs/guides/");
        assert_eq!(page.metadata["description"], "What changed in this release");
        assert_eq!(page.metadata["owner"], "docs-team");
        assert_eq!(page.metadata["lastReviewed"], "2026-11-22");
        assert_eq!(page.metadata["sidebar"], json!({ "order": 4 }));
        assert_eq!(page.metadata["slug"], "guides");
    }

    #[test]
    fn uses_explicit_slugs_without_leaving_the_published_site() {
        let base = Url::parse("https://docs.example.com/docs/").unwrap();
        let path = Path::new("guide.md");
        let page =
            StarlightPage::read(path, "---\ntitle: Guide\nslug: manual/v2\n---\n", &base).unwrap();
        assert_eq!(
            page.url.as_str(),
            "https://docs.example.com/docs/manual/v2/"
        );
        assert!(
            StarlightPage::read(path, "---\ntitle: Guide\nslug: ../private\n---\n", &base)
                .is_none()
        );
        assert!(
            StarlightPage::read(
                path,
                "---\ntitle: Guide\nslug: //example.net/path\n---\n",
                &base
            )
            .is_none()
        );
    }

    #[test]
    fn reads_literal_astro_site_and_base() {
        let config = "import { defineConfig } from 'astro/config'\n\
            export default defineConfig({\n  site: 'https://docs.example.com',\n\
            \x20 base: '/docs',\n})";
        assert_eq!(
            site_base(config).unwrap().as_str(),
            "https://docs.example.com/docs/"
        );
        assert!(
            site_base("export default defineConfig({\n  site: process.env.SITE,\n})").is_none()
        );
    }
}
