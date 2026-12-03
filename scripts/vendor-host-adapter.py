#!/usr/bin/env python3
"""Build/check a versioned in-repository host/protocol/client source bundle.

Public jterm_core/core/atlas Git pins remain fixed. No unversioned sibling
checkout is a frontend build input. This script never fetches or publishes.
"""
import argparse
import hashlib
import json
import re
from pathlib import Path
try:
 import tomllib
except ModuleNotFoundError:
 import tomli as tomllib

parser=argparse.ArgumentParser(description=__doc__)
parser.add_argument('workspace',type=Path)
parser.add_argument('--write',action='store_true')
frontends=['ember','frost','forge','anvil','aether','jwm']
parser.add_argument('--only',action='append',choices=frontends)
parser.add_argument('--companion-base', default='9aa569540091524d637a7115b64c587b9177a55b',
                    help='immutable Git revision used by downstream bundle dependencies')
args=parser.parse_args()
root=Path(__file__).resolve().parents[1]
# The overlay is versioned independently of its immutable public dependency base.
# Deriving this from HEAD would change dependency pins after committing the overlay.
base=args.companion_base
if not re.fullmatch(r'[0-9a-f]{40}', base):
 parser.error('--companion-base must be a full Git revision')
remote='https://github.com/beamiter/jcompanion.git'
def git_dep(name):return f'{name} = {{ version = "0.1.0", git = "{remote}", rev = "{base}" }}\n'
def digest(value):return hashlib.sha256(value).hexdigest()


def core_provenance(path, core_revision):
    if path.is_file():
        previous = json.loads(path.read_text())
        if 'frontend_core_revision' in previous or 'adapter_source_core_base' in previous:
            # These revisions describe the original export, independently of the consumer pin.
            provenance = {field: previous[field] for field in ('public_core_base', 'adapter_source_core_base')}
            if 'core_pin_verification' in previous:
                provenance['core_pin_verification'] = previous['core_pin_verification']
            return dict(provenance, frontend_core_revision=core_revision)
    return dict(public_core_base=core_revision)


packages=['companion-host','companion-protocol','companion-client']
inputs={}
for package in packages:
 prefix=f'vendor/{package}/'
 for source in (root/'crates'/package/'src').rglob('*'):
  if source.is_file():inputs[prefix+'src/'+str(source.relative_to(root/'crates'/package/'src'))]=source.read_bytes()
 inputs[prefix+'LICENSE']=(root/'LICENSE').read_bytes()
 cargo=f'[package]\nname = "{package}"\nversion = "0.1.0"\nedition = "2021"\nlicense = "MIT"\npublish = false\n\n[dependencies]\n'
 if package=='companion-protocol':cargo+='serde = { version = "1", features = ["derive"] }\nserde_json = "1"\n'
 elif package=='companion-client':cargo+=git_dep('companion-protocol')+'serde = { version = "1", features = ["derive"] }\nserde_json = "1"\nlibc = "0.2"\n'
 else:
  cargo+=''.join(git_dep(p) for p in ['companion-protocol','companion-client','companion-core','eva-character-atlas'])
  cargo+='serde = { version = "1", features = ["derive"] }\nserde_json = "1"\n'
  cargo+='uuid = { version = "~1.26.0", features = ["v4"] }\nlibc = "0.2"\nsha2 = "0.10"\n'
  cargo+='\n[target.\'cfg(target_os = "linux")\'.dependencies]\nwayland-client = { version = "~0.31.15", features = ["system"] }\nwayland-scanner = "~0.31.11"\n'
 inputs[prefix+'Cargo.toml']=cargo.encode()
 inputs[prefix+'upstream-Cargo.toml']=(root/'crates'/package/'Cargo.toml').read_bytes()
 if (root/'crates'/package/'origin.json').exists():inputs[prefix+'origin.json']=(root/'crates'/package/'origin.json').read_bytes()
inputs['tools/check-host-bundle.py']=(root/'scripts/check-host-bundle.py').read_bytes()
manifest=dict(schema=1,bundle='withdrawal-resume-v1',version='0.1.0',public_companion_base=base,
 scope='Exact versioned host/protocol/client source overlay with GTK frame identity and negotiated withdrawal resumption. Public core/atlas/jterm_core pins stay immutable. This is local reviewable source, not a published Git revision or installation.',
 files_sha256={name:digest(data) for name,data in sorted(inputs.items())})
for app in args.only or frontends:
 if app=='jwm':
  target=args.workspace/app
  files={name:data for name,data in inputs.items() if not name.startswith('vendor/companion-host/')}
  local_manifest=dict(manifest,bundle='desktop-native-loss-v1',
   scope='Exact desktop client/protocol source overlay. Public companion Git pins stay immutable.',
   files_sha256={name:digest(data) for name,data in sorted(files.items())})
  files['vendor/host-adapter-bundle.json']=(json.dumps(local_manifest,sort_keys=True,indent=2)+'\n').encode()
  differences=[name for name,data in files.items() if not (target/name).is_file() or (target/name).read_bytes()!=data]
  if args.write:
   for name in differences:p=target/name;p.parent.mkdir(parents=True,exist_ok=True);p.write_bytes(files[name])
  else:
   assert not differences,(app,differences)
  print(json.dumps(dict(frontend=app,files=len(files),changed=len(differences),written=args.write,bundle_manifest_sha256=digest(files['vendor/host-adapter-bundle.json']))))
  continue
 files=dict(inputs)
 src='src-tauri/src' if app=='aether' else 'src'
 files[src+'/eva_task_attention.rs']=(root/'adapters/task_attention.rs').read_bytes()
 if app in ['ember','frost']:
  files['src/eva_native_trace.rs']=(root/'adapters/eva_native_trace.rs').read_bytes()
 if app in ['forge','anvil']:
  files['src/gtk_close.rs']=(root/'adapters/gtk_close.rs').read_bytes()
  files['src/gtk_latency_trace.rs']=(root/'adapters/gtk_latency_trace.rs').read_bytes()
  files['src/gtk_work_controls.rs']=(root/'adapters/gtk_work_controls.rs').read_bytes()
  files['src/gtk_work_dock.rs']=(root/'adapters/gtk_work_dock.rs').read_bytes()
  files['src/gtk_work_wake.rs']=(root/'adapters/gtk_work_wake.rs').read_bytes()
  files['src/gtk_presentation.rs']=(root/'adapters/gtk_presentation.rs').read_bytes()
  files['src/gtk_clock_fixture.rs']=(root/'adapters/gtk_clock_fixture.rs').read_bytes()
 target=args.workspace/app
 cargo='src-tauri/Cargo.toml' if app=='aether' else 'Cargo.toml'
 core_revision=tomllib.loads((target/cargo).read_text())['dependencies']['jterm_core']['rev']
 provenance=core_provenance(target/'vendor/host-adapter-bundle.json',core_revision)
 local_manifest=dict(manifest,**provenance,files_sha256={name:digest(data) for name,data in sorted(files.items())})
 if app=='aether':
  local_manifest['cargo_manifest']=cargo
 files['vendor/host-adapter-bundle.json']=(json.dumps(local_manifest,sort_keys=True,indent=2)+'\n').encode()
 differences=[name for name,data in files.items() if not (target/name).is_file() or (target/name).read_bytes()!=data]
 if args.write:
  for name in differences:p=target/name;p.parent.mkdir(parents=True,exist_ok=True);p.write_bytes(files[name])
 else:
  assert not differences,(app,differences)
 print(json.dumps(dict(frontend=app,files=len(files),changed=len(differences),written=args.write,bundle_manifest_sha256=digest(files['vendor/host-adapter-bundle.json']))))
