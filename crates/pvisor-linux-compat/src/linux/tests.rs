// SPDX-License-Identifier: MPL-2.0

use super::*;
use rstest::rstest;

#[rstest]
#[case("syscall")]
#[case("syscall/openat2")]
#[case("syscall/openat2/short-how")]
#[case("devfs/ptmx")]
fn selection_matches_whole_components(#[case] prefix: &str) {
    let all = Suite::select(None).unwrap();
    let ids: Vec<_> = Suite::select(Some(prefix))
        .unwrap()
        .into_iter()
        .map(|c| c.id)
        .collect();
    assert!(!ids.is_empty());
    let expected: Vec<_> = all
        .into_iter()
        .filter(|c| {
            c.id.split('/')
                .take(prefix.split('/').count())
                .eq(prefix.split('/'))
        })
        .map(|c| c.id)
        .collect();
    assert_eq!(ids, expected);
}

#[rstest]
#[case("sys")]
#[case("syscall/open")]
#[case("devfs/")]
#[case("")]
fn empty_selection_is_an_error(#[case] filter: &str) {
    assert!(Suite::select(Some(filter)).is_err());
}

#[rstest]
#[case("bad")]
#[case("syscall//a")]
#[case("syscall/foo/a/b")]
#[case("syscall/foo/a")]
fn invalid_and_duplicate_ids_fail_before_filtering(#[case] id: &str) {
    let mut suite = Suite::default();
    for name in ["syscall/foo/a", id] {
        suite.case(name, 0, || Ok(json!(0)));
    }
    assert!(suite.selected(Some("syscall")).is_err());
}

fn header(target: Target) -> String {
    json!({"target":target,"arch":env::consts::ARCH,"release":"test"}).to_string()
}

#[rstest]
#[case::intact(Some(vfs::LOWER_BYTES), 0)]
#[case::overwritten(Some(b"left:NEW:right".as_slice()), 1)]
#[case::missing(None, 1)]
fn staged_copy_up_checks_the_host_after_guest_success(
    #[case] lower: Option<&[u8]>,
    #[case] exit: u8,
) {
    let root = tempfile::tempdir().unwrap();
    if let Some(bytes) = lower {
        fs::write(root.path().join(vfs::LOWER_FILE), bytes).unwrap();
    }
    let cases = Suite::select(Some(vfs::COPY_UP)).unwrap();
    let mut runs = [Target::Linux, Target::LinuxFw, Target::Rngk].map(|target| {
        let mut output = header(target);
        if target != Target::Linux {
            let row = json!({"id":vfs::COPY_UP,"result":{"Ok":"ok"}});
            output.push_str(&format!("\n{row}"));
        }
        parse(target, &cases, output.as_bytes()).unwrap()
    });
    check_staged_lower(root.path(), &mut runs[1]);
    assert_eq!(compare(&cases, &runs, None, 2, true).unwrap(), exit);
}

#[rstest]
#[case("")]
#[case("{")]
#[case("{\"id\":\"wrong\",\"result\":{\"Ok\":22}}")]
#[case("{\"id\":\"syscall/openat2/short-how\",\"result\":{\"Ok\":22}}\nextra")]
fn missing_malformed_or_extra_output_fails(#[case] rows: &str) {
    let cases = Suite::select(Some("syscall/openat2/short-how")).unwrap();
    let out = format!("{}\n{rows}", header(Target::Linux));
    assert!(parse(Target::Linux, &cases, out.as_bytes()).is_err());
    assert!(parse(Target::LinuxFw, &cases, out.as_bytes()).is_err());
}

#[rstest]
#[case([22,22,22],0)]
#[case([22,38,22],1)]
#[case([22,22,38],1)]
#[case([22,38,38],1)]
#[case([38,38,38],1)]
fn compare_checks_each_guest_and_the_independent_contract(
    #[case] values: [i32; 3],
    #[case] exit: u8,
) {
    let cases = Suite::select(Some("syscall/openat2/short-how")).unwrap();
    let runs = std::array::from_fn(|i| {
        let target = [Target::Linux, Target::LinuxFw, Target::Rngk][i];
        let row = json!({"id":cases[0].id,"result":{"Ok":values[i]}});
        parse(
            target,
            &cases,
            format!("{}\n{row}", header(target)).as_bytes(),
        )
        .unwrap()
    });
    let out = tempfile::NamedTempFile::new().unwrap();
    assert_eq!(
        compare(&cases, &runs, Some(out.path()), 2, false).unwrap(),
        exit
    );
    let report: Value = serde_json::from_slice(&fs::read(out.path()).unwrap()).unwrap();
    assert_eq!(report["failed"], exit);
    assert_eq!(report["cases"][0]["observations"]["rngk"]["Ok"], values[2]);
}
