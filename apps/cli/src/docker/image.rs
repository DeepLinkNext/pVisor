use super::*;
use super::{
    format::{Format, write_table},
    query::Filters,
};
use pvisor_daemon::api::{PreparedCatalog, PreparedCatalogService};
use serde_json::{Value, json};
use std::io::IsTerminal;

fn split_tag(reference: &str) -> (&str, &str) {
    match reference.rsplit_once(':') {
        Some((repository, tag)) if !tag.contains('/') => (repository, tag),
        _ => (reference, "latest"),
    }
}

pub(super) fn images(args: ListImages) -> anyhow::Result<i32> {
    let filters = Filters::parse(&args.filters, true)?;
    let format = args.format.as_deref().map(Format::parse).transpose()?;
    let images: Vec<(String, docker::Image)> = if let Some(directory) = args.images_dir {
        PreparedCatalog::new(directory).list()?
    } else {
        Store::discover()?
            .images()?
            .into_iter()
            .map(|image| (image.reference.clone(), image))
            .collect()
    };
    let mut table = (!args.quiet && format.is_none() && io::stdout().is_terminal())
        .then(|| vec![["REPOSITORY", "TAG", "IMAGE ID"].map(str::to_owned)]);
    if !args.quiet {
        if let Some(format) = &format {
            if let Some(header) = format.header() {
                println!("{header}");
            }
        } else if table.is_none() {
            println!("REPOSITORY\tTAG\tIMAGE ID");
        }
    }
    let mut ids = std::collections::BTreeSet::new();
    for (reference, image) in images {
        let (repository, tag) = split_tag(&reference);
        if args
            .repository
            .as_ref()
            .is_some_and(|filter| filter != &reference && filter != repository)
        {
            continue;
        }
        let mut metadata = if args.format.is_some() || !args.filters.is_empty() {
            image.inspect()?
        } else {
            Value::Null
        };
        if !metadata.is_null() {
            // Reference filters select individual catalog tags, not every alias of an ID.
            metadata["RepoTags"] = json!([reference]);
        }
        if !filters.matches(&metadata, true)? {
            continue;
        }
        let id = if args.no_trunc {
            &image.id
        } else {
            image.id.get(7..19).context("invalid image ID")?
        };
        if args.quiet {
            if ids.insert(id.to_owned()) {
                println!("{id}");
            }
        } else if let Some(format) = &format {
            println!(
                "{}",
                format.render(&json!({
                    "ID": id,"Repository": repository,"Tag": tag,"Digest": image.digest,
                    "CreatedAt": metadata["Created"]
                }))?
            );
        } else if let Some(table) = &mut table {
            table.push([repository, tag, id].map(str::to_owned));
        } else {
            println!("{repository}\t{tag}\t{id}");
        }
    }
    if let Some(table) = table {
        write_table(&mut io::stdout().lock(), &table)?;
    }
    Ok(0)
}

pub(super) fn rmi(store: Store, args: RemoveImages) -> anyhow::Result<i32> {
    batch(&args.images, |selector| {
        for tag in store.rmi(selector, args.force)? {
            println!("Untagged: {tag}");
        }
        Ok(())
    })
}
