use std::path::Path;

use pixy_ext_host::transpile::transpile;

#[test]
fn strips_type_annotations_and_unused_type_imports() {
    let source = "import type { A } from 'x';\nimport { b, type C } from 'y';\nenum Mode { On, Off }\ninterface Shape { id: number }\nexport default function make(input: string, shape?: Shape): number { return b(input as unknown as string).length; }\n";
    let output = transpile(source, Path::new("ext.ts")).unwrap();
    assert!(!output.contains("interface"), "{output}");
    assert!(!output.contains(": string"), "{output}");
    assert!(!output.contains("type C"), "{output}");
    assert!(!output.contains("from \"x\""), "{output}");
    assert!(output.contains("import { b } from \"y\""), "{output}");
    assert!(output.contains("Mode"), "{output}");
    assert!(output.contains("export default function make"), "{output}");
}

#[test]
fn reports_syntax_errors_with_the_file_name() {
    let error = transpile("export default function (", Path::new("broken.ts")).unwrap_err();
    assert!(error.starts_with("broken.ts: "), "{error}");
}
