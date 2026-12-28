name := 'cosmic-ext-prattle'
export APPID := 'dev.kuiperbelt.Prattle'

# Runs on any x86-64 processor with AVX2 instead of only on ones like the machine that built it.
# Named one by one: ggml leaves them all out in a package build, which sets SOURCE_DATE_EPOCH.
export TRANSCRIBE_CMAKE_ARGS := '-DGGML_NATIVE=OFF' + if arch() == 'x86_64' { ' -DGGML_SSE42=ON -DGGML_AVX=ON -DGGML_AVX2=ON -DGGML_BMI2=ON -DGGML_FMA=ON -DGGML_F16C=ON' } else { '' }

rootdir := ''
prefix := '/usr'

base-dir := absolute_path(clean(rootdir / prefix))

cargo-target-dir := env('CARGO_TARGET_DIR', 'target')
bin-src := cargo-target-dir / 'release' / name
bin-dst := base-dir / 'bin' / name

# Puts text into other programs. Other apps ship the same program and share the one that runs.
typing-src := cargo-target-dir / 'release' / 'typing'
typing-dst := base-dir / 'lib' / name / 'typing'

desktop-src := 'res' / (APPID + '.desktop')
desktop-dst := base-dir / 'share' / 'applications' / (APPID + '.desktop')

# The resident service starts with the session, so the models are loaded when the key is pressed.
autostart-src := 'res' / (APPID + '.autostart.desktop')
autostart-dst := clean(rootdir / '/etc') / 'xdg' / 'autostart' / (APPID + '.desktop')

metainfo-src := 'res' / (APPID + '.metainfo.xml')
metainfo-dst := base-dir / 'share' / 'metainfo' / (APPID + '.metainfo.xml')

man-src := 'res' / name + '.1'
man-dst := base-dir / 'share' / 'man' / 'man1' / (name + '.1')

icon-src := 'res' / (APPID + '.svg')
icon-dst := base-dir / 'share' / 'icons' / 'hicolor' / 'scalable' / 'apps' / (APPID + '.svg')

# The app under its earlier ID, for a dock pin that still names it.
before := 'io.github.prestonbrown.cosmic_ext_prattle.desktop'
before-src := 'res' / 'before' / before
before-dst := base-dir / 'share' / 'applications' / before
icon-symbolic-src := 'res' / (APPID + '-symbolic.svg')
icon-symbolic-dst := base-dir / 'share' / 'icons' / 'hicolor' / 'symbolic' / 'apps' / (APPID + '-symbolic.svg')

default: build-release

clean:
    cargo clean

clean-vendor:
    rm -rf .cargo .cargo-vendor

# Rewrites THIRD-PARTY-LICENSES.md and fails if a crate's license does not fit GPL-3.0-or-later.
third-party:
    scripts/gen-third-party.py > THIRD-PARTY-LICENSES.md

build-debug *args:
    cargo build {{args}}

build-release *args: (build-debug '--release' args)

build-vendored *args: vendor (build-release '--frozen --offline' args)

test *args:
    cargo test --release --workspace {{args}}

fmt:
    cargo fmt --check

install:
    install -Dm0755 {{bin-src}} {{bin-dst}}
    install -Dm0755 {{typing-src}} {{typing-dst}}
    install -Dm0644 {{desktop-src}} {{desktop-dst}}
    install -Dm0644 {{before-src}} {{before-dst}}
    install -Dm0644 {{metainfo-src}} {{metainfo-dst}}
    install -Dm0644 {{man-src}} {{man-dst}}
    install -Dm0644 {{autostart-src}} {{autostart-dst}}
    install -Dm0644 {{icon-src}} {{icon-dst}}
    install -Dm0644 {{icon-symbolic-src}} {{icon-symbolic-dst}}

uninstall:
    rm -f {{bin-dst}} {{typing-dst}} {{desktop-dst}} {{before-dst}} {{metainfo-dst}} {{man-dst}} {{autostart-dst}} {{icon-dst}} {{icon-symbolic-dst}}

vendor:
    #!/usr/bin/env bash
    set -euxo pipefail
    rm -rf .cargo .cargo-vendor
    mkdir -p .cargo
    cargo vendor --locked .cargo-vendor > .cargo/config.toml

# Builds the .deb via dpkg-buildpackage (runs `just install` through debian/rules)
package:
    #!/usr/bin/env bash
    set -euxo pipefail
    version="$(dpkg-parsechangelog -S Version)"
    arch="$(dpkg-architecture -q DEB_HOST_ARCH)"
    deb="../{{name}}_${version}_${arch}.deb"
    rm -f "${deb}"
    # The vendored sources would redirect every later cargo build in this checkout.
    trap 'rm -rf .cargo .cargo-vendor' EXIT
    dpkg-buildpackage -us -uc -b
    ls -lh "${deb}"
    echo "built ${deb}"
