"""Build in a private temporary directory and exercise the owned fixture."""

import argparse
import fcntl
import json
import os
from pathlib import Path
import shutil
import subprocess
import tempfile

from ozagia.index.js_bindings import parse

HERE = Path(__file__).resolve().parent
DIRECT = HERE.parents[1] / 'j13/direct'


def graph(source):
    root = parse(source, 'reply.js').root_node
    if root.has_error or len(root.named_children) != 1:
        return 'unmatched'
    fn = root.named_children[0]
    if fn.type != 'function_declaration':
        return 'unmatched'
    body = fn.child_by_field_name('body')
    facts = [fn.type, fn.child_by_field_name('name').text.decode(),
             fn.child_by_field_name('parameters').text.decode()]
    facts.extend(node.type for node in body.named_children)
    stack = [body]
    while stack:
        node = stack.pop()
        if node.type in ('call_expression', 'assignment_expression', 'template_substitution'):
            facts.append(node.type + ':' + node.named_children[0].text.decode())
        stack.extend(reversed(node.named_children))
    return '|'.join(facts)


def build(work):
    for name in ('src/lib.rs', 'copy_control/addon/src/lib.rs'):
        dest = work / name
        dest.parent.mkdir(parents=True, exist_ok=True)
        shutil.copyfile(DIRECT / name, dest)
    rust = ['rustc', '--edition=2021', '-O', '-Ccodegen-units=1', '-Clto=thin']
    subprocess.run([*rust, '--crate-type=rlib', '--crate-name=j13_direct',
                    'src/lib.rs'], cwd=work, check=True)
    subprocess.run([*rust, '--crate-type=cdylib', '--crate-name=copy_napi',
                    '--extern', 'j13_direct=libj13_direct.rlib',
                    'copy_control/addon/src/lib.rs'], cwd=work, check=True)
    subprocess.run(['rustc', '--edition=2021', HERE / 'select.rs', '-o', work / 'select'], check=True)
    return work / 'libcopy_napi.so'


def sealed(path):
    fd = os.memfd_create(path.name, os.MFD_ALLOW_SEALING | os.MFD_CLOEXEC)
    with open(fd, 'wb', closefd=False) as out:
        out.write(path.read_bytes())
    # Linux UAPI: F_ADD_SEALS, WRITE | GROW | SHRINK | SEAL. Some standalone
    # Python builds omit these constants even when memfd_create is available.
    fcntl.fcntl(fd, 1033, 0x0F)
    os.lseek(fd, 0, 0)
    return fd


def main():
    parser = argparse.ArgumentParser()
    parser.add_argument('engine', type=Path)
    parser.add_argument('libnode', type=Path)
    parser.add_argument('--native', action='store_true')
    args = parser.parse_args()
    with tempfile.TemporaryDirectory() as tmp:
        work = Path(tmp)
        artifact = build(work)
        fd = sealed(artifact)
        # Exercise replacement after snapshot, before either hash or dispatch.
        artifact.write_bytes(b'replaced')
        source = work / 'reply.js'
        source.write_bytes((HERE / 'reply.js').read_bytes())
        original = source.read_bytes()
        source.write_bytes(original.replace(b'sample', b'edited'))
        variants = [original, source.read_bytes(), original.replace(b'j * 13', b'j * 14')]
        inputs = [dict(source=s.decode(), graph=graph(s)) for s in variants]
        engine, node = sealed(args.engine), sealed(args.libnode)
        (work / 'libnode.so.137').symlink_to(f'/proc/self/fd/{node}')
        subprocess.run([f'/proc/self/fd/{engine}', HERE / 'test.cjs', work / 'select',
                        str(fd), str(node)], pass_fds=(fd, engine, node),
                       env={'LD_LIBRARY_PATH': str(work)}, check=True, text=True,
                       input=json.dumps(dict(native=args.native, inputs=inputs)))


if __name__ == '__main__':
    main()
