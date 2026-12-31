"""Translate nextest's Rust module names to Anchr 0.3's file-based names.

Read Anchr's (binary, test, file) TSV from stdin. Only rename exact matches
in a separate copy of the JUnit reports; never infer a result by test suffix.
"""

from collections import defaultdict
from pathlib import Path
import re
import sys
import xml.etree.ElementTree as ET


# wrq splits test modules with literal #[path] and include! declarations.
DECLARATION = re.compile(
    r'^(?:#\[path = "([^"]+)"\]\n)?(?:pub(?:\(\w+\))? )?mod (\w+);'
    r'|^include!\("([^"]+)"\);', re.MULTILINE
)


def modules(file, prefix=()):
    yield file, prefix
    for path, name, include in DECLARATION.findall(file.read_text()):
        if include or path:
            child = (file.parent / (include or path)).resolve()
        else:
            base = file.parent if file.name in ('lib.rs', 'mod.rs') else file.with_suffix('')
            child = base / f'{name}.rs'
            if not child.is_file():
                child = base / name / 'mod.rs'
        if child.is_file():
            yield from modules(child, prefix if include else (*prefix, name))


def names_by_binary(rows):
    links = defaultdict(dict)
    for row in rows:
        binary, name, file = row.rstrip('\n').split('\t')
        links[binary][name] = Path(file).resolve()
    names = {}
    for binary, tests in links.items():
        root = Path('crates', binary, 'src').resolve()
        paths = defaultdict(set)
        for file, parts in modules(root / 'lib.rs'):
            paths[file].add(parts)
        for name, file in tests.items():
            # Keep any inline modules and the function name from Anchr's Rust parser.
            suffix = name.split('::')[len(file.relative_to(root).parts):]
            for parts in paths[file]:
                key = binary, '::'.join((*parts, *suffix))
                if names.setdefault(key, name) != name:
                    sys.exit(f'Ambiguous Rust evidence: {key}')
    return names


def main():
    source, dest = map(Path, sys.argv[1:])
    files = sorted(source.rglob('*.xml')) if source.is_dir() else [source]
    if not files:
        sys.exit(f'No JUnit reports in {source}')
    names = names_by_binary(sys.stdin)
    for index, file in enumerate(files):
        report = ET.parse(file)
        for suite in report.iter('testsuite'):
            for case in suite.findall('testcase'):
                key = suite.get('name'), case.get('name')
                if key in names:
                    case.set('name', names[key])
        report.write(dest / f'{index}.xml', encoding='utf-8', xml_declaration=True)


if __name__ == '__main__':
    main()
