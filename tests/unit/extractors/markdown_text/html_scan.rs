use std::fs;

use tempfile::TempDir;

use super::*;
use crate::scanner::scan_repo_with_limit;

fn scan_doc(is_xml: bool, lines: &[&str]) -> (Vec<String>, Vec<String>) {
    let mut lex = HtmlLexState::new(is_xml);
    let mut outside = String::new();
    let mut comments = Vec::new();
    for &line in lines {
        lex.scan_line(
            line,
            |chunk| outside.push_str(chunk),
            |seg| comments.push(seg.to_owned()),
        );
        outside.push('\n');
    }
    (outside.lines().map(str::to_owned).collect(), comments)
}

#[test]
fn test_html_scan_pass42_h20_ignores_cdata_quoted_attrs_and_raw_text_elements() {
    // Arrange & Act (Pass 42 #20 / H20):
    // 1. Quoted attributes across single and multi-line tags, PIs, and DOCTYPE declarations
    let (xml_out, xml_comments) = scan_doc(
        true,
        &[
            "<?xml version=\"1.0\" note=\"<!-- fake_pi -->\"?>",
            "<!DOCTYPE root [",
            "  <!ENTITY x '<!-- fake_dtd -->'>",
            "]>",
            "<root",
            "  attr=\"<!-- fake_dq -->\"",
            "  other='<!-- fake_sq -->'>",
            "  <![CDATA[",
            "    <!-- fake_cdata -->",
            "  ]]>",
            "  <script><!-- real_xml_script --></script>",
            "  <!-- real_xml -->",
            "</root>",
        ],
    );

    // 2. HTML <script> and <style> raw text (case-insensitive, multiline, quoted attr in open tag)
    let (html_out, html_comments) = scan_doc(
        false,
        &[
            "<SCRIPT data-end=\"</script>\">",
            "  const s = \"<!-- fake_script -->\";",
            "</ScRiPt>",
            "<style type='text/css'>",
            "  /* <!-- fake_style --> */",
            "</STYLE>",
            "<div title=\"don't <!-- fake_attr -->\">ok</div>",
            "<p>a < \"b\" <!--> <!-- real_html --></p>",
        ],
    );

    // Assert
    assert_eq!(xml_comments, vec![" real_xml_script ", " real_xml "]);
    assert!(xml_out.iter().any(|l| l.contains("fake_cdata")));
    assert_eq!(html_comments, vec!["", " real_html "]);
    assert!(html_out.iter().any(|l| l.contains("fake_script")));
    assert!(html_out.iter().any(|l| l.contains("fake_style")));
    assert!(html_out.iter().any(|l| l.contains("fake_attr")));
}

#[test]
fn test_html_scan_pass42_h20_scanner_integration_xml_html_htm() {
    // Arrange
    let dir = TempDir::new().unwrap();
    fs::write(
        dir.path().join("config.xml"),
        concat!(
            "<?xml version=\"1.0\" note=\"<!-- claimlock: fake_pi.txt (exists) -->\"?>\n",
            "<!DOCTYPE cfg [ <!ENTITY e \"<!-- claimlock: fake_dtd.txt (exists) -->\"> ]>\n",
            "<cfg note='<!-- claimlock: fake_attr.txt (exists) -->'>\n",
            "  <![CDATA[\n",
            "    <!-- claimlock: fake_cdata.txt (exists) -->\n",
            "  ]]>\n",
            "  <script><!-- claimlock: real_xml_script.txt (exists) --></script>\n\n",
            "  <!-- claimlock: real_xml.txt (exists) -->\n",
            "  <port>8080</port>\n",
            "</cfg>\n",
        ),
    )
    .unwrap();
    fs::write(
        dir.path().join("page.html"),
        concat!(
            "<div data-x=\"<!-- claimlock: fake_dq.txt (exists) -->\" data-y='<!-- claimlock: fake_sq.txt (exists) -->'></div>\n",
            "<script type=\"text/javascript\" data-close=\"</script>\">\n",
            "  const x = \"<!-- claimlock: fake_script.txt (exists) -->\";\n",
            "</SCRIPT><p>After script</p><!-- claimlock: real_after_script.txt (exists) -->\n",
            "<STYLE>\n",
            "  /* <!-- claimlock: fake_style.txt (exists) --> */\n",
            "</style>\n",
            "<![CDATA[<!-- claimlock: fake_html_cdata.txt (exists) -->]]>\n",
            "<!--> <!-- claimlock: real_after_abrupt.txt (exists) -->\n",
        ),
    )
    .unwrap();
    fs::write(
        dir.path().join("page.htm"),
        "<script>let a = '<!-- claimlock: fake_htm.txt (exists) -->';</script><!-- claimlock: real_htm.txt (exists) -->\n",
    )
    .unwrap();

    // Act
    let xml_res =
        scan_repo_with_limit(dir.path(), &["config.xml".to_owned()], 1024 * 1024).unwrap();
    let html_res =
        scan_repo_with_limit(dir.path(), &["page.html".to_owned()], 1024 * 1024).unwrap();
    let short_res =
        scan_repo_with_limit(dir.path(), &["page.htm".to_owned()], 1024 * 1024).unwrap();

    // Assert
    assert_eq!(xml_res.errors, Vec::new());
    let xml_targets: Vec<String> = xml_res
        .directives
        .iter()
        .map(crate::models::Directive::target)
        .collect();
    assert_eq!(xml_targets, vec!["real_xml_script.txt", "real_xml.txt"]);
    assert_eq!(
        xml_res.directives[1].claim_text,
        "<port>8080</port>\n</cfg>"
    );

    assert_eq!(html_res.errors, Vec::new());
    let html_targets: Vec<String> = html_res
        .directives
        .iter()
        .map(crate::models::Directive::target)
        .collect();
    assert_eq!(
        html_targets,
        vec!["real_after_script.txt", "real_after_abrupt.txt"]
    );

    assert_eq!(short_res.errors, Vec::new());
    let short_targets: Vec<String> = short_res
        .directives
        .iter()
        .map(crate::models::Directive::target)
        .collect();
    assert_eq!(short_targets, vec!["real_htm.txt"]);
}

#[test]
fn test_html_scan_pass43_tag_quotes_require_equals() {
    // Arrange (Pass 43 #3): `<b` in prose + apostrophe without `=` must not open a quote,
    // while valid `=`-preceded attributes (with spaces/newlines), DOCTYPE, and PI stay masked.
    let dir = TempDir::new().unwrap();
    fs::write(
        dir.path().join("p43_quotes.html"),
        concat!(
            "<p>if a<b then it's bad</p>\n",
            "<!-- claimlock: real/after_lt_apostrophe.txt (exists) -->\n",
            "<p>if a<b && c=1 then it's \"still\" bad</p>\n",
            "<!-- claimlock: real/after_eq_token_apostrophe.txt (exists) -->\n",
            "<div data-a = \"<!-- claimlock: fake/sp_eq.txt (exists) -->\" data-b=\n",
            "  '<!-- claimlock: fake/nl_eq.txt (exists) -->' \"stray></div>\n",
            "<!-- claimlock: real/after_valid_and_stray_quote.txt (exists) -->\n",
            "<!DOCTYPE html PUBLIC \"<!-- claimlock: fake/dtd.txt (exists) -->\">\n",
            "<?pi \"<!-- claimlock: fake/pi.txt (exists) -->\"?>\n",
        ),
    )
    .unwrap();

    // Act
    let res =
        scan_repo_with_limit(dir.path(), &["p43_quotes.html".to_owned()], 1024 * 1024).unwrap();

    // Assert
    assert_eq!(res.errors, Vec::new());
    let targets: Vec<String> = res
        .directives
        .iter()
        .map(crate::models::Directive::target)
        .collect();
    assert_eq!(
        targets,
        vec![
            "real/after_lt_apostrophe.txt",
            "real/after_eq_token_apostrophe.txt",
            "real/after_valid_and_stray_quote.txt",
        ]
    );
}

#[test]
fn test_html_scan_pass43_rcdata_textarea_and_title_masking() {
    // Arrange (Pass 43 #9): HTML `<textarea>` and `<title>` RCDATA elements mask `<!-- ... -->`
    // in `.html`/`.htm`, while `.xml` and prefix-sharing custom tags remain normal elements.
    let dir = TempDir::new().unwrap();
    fs::write(
        dir.path().join("p43_rcdata.html"),
        concat!(
            "<textarea><!-- claimlock: fake/textarea_inline.txt (exists) --></textarea>\n",
            "<TEXTAREA placeholder=\"</textarea>\">\n",
            "  <!-- claimlock: fake/textarea_multi.txt (exists) -->\n",
            "</TeXtArEa>\n",
            "<!-- claimlock: real/after_textarea.txt (exists) -->\n",
            "<html><head><title><!-- claimlock: fake/title_inline.txt (exists) --></title></head></html>\n",
            "<TITLE>\n",
            "  <!-- claimlock: fake/title_multi.txt (exists) -->\n",
            "</Title>\n",
            "<!-- claimlock: real/after_title.txt (exists) -->\n",
            "<textarea-custom><!-- claimlock: real/custom_ta.txt (exists) --></textarea-custom>\n",
            "<titlebar><!-- claimlock: real/titlebar.txt (exists) --></titlebar>\n",
        ),
    )
    .unwrap();
    fs::write(
        dir.path().join("p43_rcdata.htm"),
        concat!(
            "<title><!-- claimlock: fake/htm_title.txt (exists) --></title>\n",
            "<textarea><!-- claimlock: fake/htm_ta.txt (exists) --></textarea>\n",
            "<!-- claimlock: real/htm_after.txt (exists) -->\n",
        ),
    )
    .unwrap();
    fs::write(
        dir.path().join("p43_rcdata.xml"),
        concat!(
            "<feed>\n",
            "  <title><!-- claimlock: real/xml_title.txt (exists) --></title>\n",
            "  <textarea><!-- claimlock: real/xml_ta.txt (exists) --></textarea>\n",
            "</feed>\n",
        ),
    )
    .unwrap();

    // Act
    let html_res =
        scan_repo_with_limit(dir.path(), &["p43_rcdata.html".to_owned()], 1024 * 1024).unwrap();
    let short_res =
        scan_repo_with_limit(dir.path(), &["p43_rcdata.htm".to_owned()], 1024 * 1024).unwrap();
    let xml_res =
        scan_repo_with_limit(dir.path(), &["p43_rcdata.xml".to_owned()], 1024 * 1024).unwrap();

    // Assert
    let collect = |res: &crate::scanner::ScanResult| -> Vec<String> {
        assert_eq!(res.errors, Vec::new());
        res.directives
            .iter()
            .map(crate::models::Directive::target)
            .collect()
    };
    assert_eq!(
        collect(&html_res),
        vec![
            "real/after_textarea.txt",
            "real/after_title.txt",
            "real/custom_ta.txt",
            "real/titlebar.txt",
        ]
    );
    assert_eq!(collect(&short_res), vec!["real/htm_after.txt"]);
    assert_eq!(
        collect(&xml_res),
        vec!["real/xml_title.txt", "real/xml_ta.txt"]
    );
}

#[test]
fn test_html_scan_pass44_html_unquoted_attr_eq_rawtext_bang_and_bogus() {
    let dir = TempDir::new().unwrap();
    fs::write(
        dir.path().join("p44_html.html"),
        concat!(
            "<a href=https://x?a=\">x</a>\n",
            "<!-- claimlock: real/after_unquoted_dq.txt (exists) -->\n",
            "<input value=a='b>\n",
            "<!-- claimlock: real/after_unquoted_sq.txt (exists) -->\n",
            "<a href=https://x?a=1 data-q=\"<!-- claimlock: fake/quoted_after_unquoted.txt (exists) -->\">ok</a>\n",
            "<xmp><!-- claimlock: fake/xmp.txt (exists) --></xmp>\n",
            "<iframe src=\"x\"><!-- claimlock: fake/iframe.txt (exists) --></iframe>\n",
            "<noembed><!-- claimlock: fake/noembed.txt (exists) --></noembed>\n",
            "<noframes><!-- claimlock: fake/noframes.txt (exists) --></noframes>\n",
            "<!-- claimlock: real/after_rawtext_tags.txt (exists) -->\n",
            "<!-- closed by bang --!> <!-- claimlock: real/after_bang_close.txt (exists) -->\n",
            "<!-- claimlock: real/bang_directive.txt (exists) --!>\n",
            "<?bogus 'unclosed > <!-- claimlock: real/after_bogus_pi.txt (exists) -->\n",
            "<!foo \"unclosed > <!-- claimlock: real/after_bogus_decl.txt (exists) -->\n",
            "<!doctypex 'unclosed > <!-- claimlock: real/after_bogus_dtx.txt (exists) -->\n",
            "<?pi \"<!-- claimlock: fake/bogus_pi_nested.txt (exists) -->\"?>\n",
            "<!DOCTYPE html PUBLIC \"<!-- claimlock: fake/doctype_quoted.txt (exists) -->\">\n",
            "<plaintext>\n",
            "<!-- claimlock: fake/inside_plaintext.txt (exists) -->\n",
            "</plaintext>\n",
            "<!-- claimlock: fake/after_plaintext_close_tag.txt (exists) -->\n",
        ),
    )
    .unwrap();

    let html_res =
        scan_repo_with_limit(dir.path(), &["p44_html.html".to_owned()], 1024 * 1024).unwrap();
    assert_eq!(html_res.errors, Vec::new());
    let targets: Vec<String> = html_res
        .directives
        .iter()
        .map(crate::models::Directive::target)
        .collect();
    assert_eq!(
        targets,
        vec![
            "real/after_unquoted_dq.txt",
            "real/after_unquoted_sq.txt",
            "real/after_rawtext_tags.txt",
            "real/after_bang_close.txt",
            "real/bang_directive.txt",
            "real/after_bogus_pi.txt",
            "real/after_bogus_decl.txt",
            "real/after_bogus_dtx.txt",
        ]
    );
}

#[test]
fn test_html_scan_pass44_xml_pi_dtd_comments_and_bang() {
    let dir = TempDir::new().unwrap();
    fs::write(
        dir.path().join("p44_xml.xml"),
        concat!(
            "<?target don't worry ?>\n",
            "<!-- claimlock: real/after_xml_pi.txt (exists) -->\n",
            "<?target \"don't > swallow ?>\n",
            "<!-- claimlock: real/after_xml_pi_gt.txt (exists) -->\n",
            "<!DOCTYPE r [<!-- don't break -->]>\n",
            "<!-- claimlock: real/after_dtd_comment.txt (exists) -->\n",
            "<!DOCTYPE r [\n",
            "  <!-- don't\n",
            "  break -->\n",
            "  <!ENTITY e \"<!-- claimlock: fake/dtd_entity.txt (exists) -->\">\n",
            "]>\n",
            "<!-- claimlock: real/after_multiline_dtd_comment.txt (exists) -->\n",
            "<!-- xml --!> <!-- claimlock: fake/xml_bang_still_comment.txt (exists) --> -->\n",
            "<r><xmp><!-- claimlock: real/xml_xmp.txt (exists) --></xmp></r>\n",
        ),
    )
    .unwrap();

    let xml_res =
        scan_repo_with_limit(dir.path(), &["p44_xml.xml".to_owned()], 1024 * 1024).unwrap();
    assert_eq!(xml_res.errors, Vec::new());
    let targets: Vec<String> = xml_res
        .directives
        .iter()
        .map(crate::models::Directive::target)
        .collect();
    assert_eq!(
        targets,
        vec![
            "real/after_xml_pi.txt",
            "real/after_xml_pi_gt.txt",
            "real/after_dtd_comment.txt",
            "real/after_multiline_dtd_comment.txt",
            "real/xml_xmp.txt",
        ]
    );
}

#[test]
fn test_html_scan_pass45_script_double_escaped_state_whatwg() {
    // Arrange (#34): WHATWG HTML5 §13.2.5.17–31 `<script>` escaped / double-escaped states.
    let dir = TempDir::new().unwrap();
    fs::write(
        dir.path().join("p45_script.html"),
        concat!(
            "<script>\n",
            "<!-- <script></script> -->\n",
            "// <!-- claimlock: fake/after_double_escaped.txt (exists) -->\n",
            "</script>\n",
            "<!-- claimlock: real/after_double_escaped.txt (exists) -->\n",
            "<script>\n",
            "<!--\n",
            "var s = \"<SCRIPT>x</SCRIPT>\";\n",
            "var t = \"<!-- claimlock: fake/multi_double_escaped.txt (exists) -->\";\n",
            "-->\n",
            "</script>\n",
            "<!-- claimlock: real/after_multi_double_escaped.txt (exists) -->\n",
            "<script><!--></script><!-- claimlock: real/after_abrupt_script1.txt (exists) -->\n",
            "<script><!---></script><!-- claimlock: real/after_abrupt_script2.txt (exists) -->\n",
            "<script><!-- var x = 1; </script><!-- claimlock: real/after_escaped_close.txt (exists) -->\n",
            "<script><!-- <script> var x = 1; --> </script><!-- claimlock: real/after_de_dash_close.txt (exists) -->\n",
            "<script>var x = \"<script></script>\";</script><!-- claimlock: real/after_normal_close.txt (exists) -->\n",
        ),
    )
    .unwrap();

    // Act
    let res =
        scan_repo_with_limit(dir.path(), &["p45_script.html".to_owned()], 1024 * 1024).unwrap();

    // Assert
    assert_eq!(res.errors, Vec::new());
    let targets: Vec<String> = res
        .directives
        .iter()
        .map(crate::models::Directive::target)
        .collect();
    assert_eq!(
        targets,
        vec![
            "real/after_double_escaped.txt",
            "real/after_multi_double_escaped.txt",
            "real/after_abrupt_script1.txt",
            "real/after_abrupt_script2.txt",
            "real/after_escaped_close.txt",
            "real/after_de_dash_close.txt",
            "real/after_normal_close.txt",
        ]
    );
}
