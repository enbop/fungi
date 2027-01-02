#!/bin/sh
# Build-time inputs only. Verify each release before using any of its files.
set -eu
github=https://github.com/enbop
pool=https://deb.debian.org/debian/pool/main
mkdir -p components defaults welcome licenses/static-site licenses/webdav licenses/filebrowser-lite

fetch() {
    curl -q --proto '=https' --proto-redir '=https' -fsSL --max-time 180 --retry 2 "$1" -o "$2"
    printf '%s  %s\n' "$3" "$2" | sha256sum -c -
}

# Keep the complete published notice and provenance packages beside the image's components.
service() (
    name=$1
    url="$github/$2/releases/download/$3"
    cd "licenses/$4"
    fetch "$url/$name-release.sha256" "$name-release.sha256" "$5"
    while read -r sha file; do
        fetch "$url/$file" "$file" "$sha"
    done < "$name-release.sha256"
    mv "$name.wasm" ../../components/
)
service filebrowser-lite-wasi filebrowser-lite lite-v0.4.1 filebrowser-lite \
    aeb3a24e623bf55ce9d37af61342ff0c9773867d4a4226ac7d963a3f104c7c58
service webdav-wasi webdav-wasi v0.2.1 webdav \
    9e1b3855ca8b793d1c1f40004cb91f86c4f533148f933a50b771eb4690ca474a

(
    cd licenses/static-site
    url="$github/static-site-wasi/releases/download/v0.1.0"
    fetch "$url/SHA256SUMS" SHA256SUMS 27964297e13ecb4dbb1fb2cb3e75eb668da172f7cf0103d87b2bdaa98e8e6ba1
    while read -r sha file; do
        fetch "$url/$file" "$file" "$sha"
    done < SHA256SUMS
    mv static-site.wasm ../../components/
    # Never extract archive paths. Select just the two regular files from the pinned ZIP.
    for file in index.html style.css; do
        unzip -p welcome.zip "public/$file" > "../../welcome/$file"
    done
    cd ../../welcome
    echo '49ffac82af9fb50c8151a488fba1a40a5b6e424b08c569dc7cb38333a472175e  index.html' | sha256sum -c -
    echo 'f65deb79e332df9d1280c3c306662a09594a20b3215079a5eb44a8105abf134f  style.css' | sha256sum -c -
)
(cd components && sha256sum *.wasm > ../SHA256SUMS)

# Keep only the catalog front matter. Use the verified local files instead of the catalog URLs.
(
    cd defaults
    url="$github/fungi-service-recipes/releases/download/v0.9.3"
    fetch "$url/LICENSE" LICENSE 8117138783473ded1e7d3f02fb50ac31d8c09bcc33f4768edfa2dc27b066646d
    fetch "$url/filebrowser-lite.fungi.md" filebrowser-lite.fungi.md \
        34477667b7fe6b9d6f65cea2ae4597c4052800df2d456bcb29ac1576159d469f
    fetch "$url/webdav.fungi.md" webdav.fungi.md \
        15583573525d14d9083db4cbc92ee36bb9d2c117498188bd00bd832f18c6549d
    fetch "$url/static-site.fungi.md" static-site.fungi.md \
        72b43454605a3b6e632a12743e241889b8d0ad98b475639c125bbff66b054263
    sed -i -n '1,/^---$/ { s@^    url: .*/\([^/]*\)$@    file: /opt/fungi/components/\1@; p; }' *.fungi.md
    for file in *.fungi.md; do grep -q '^    file: /opt/fungi/components/' "$file"; done
)

# Ship the corresponding Debian source packages, including patches and build instructions.
mkdir -p licenses/debian
cd licenses/debian
while read -r sha path; do
    fetch "$pool/$path" "${path##*/}" "$sha"
done <<'SOURCES'
9c01fe128b0eeded371c70e37d474fdb5055f71b5d0a778db44c6b0c62d3a7fa b/busybox/busybox_1.35.0-4+deb12u1.dsc
faeeb244c35a348a334f4a59e44626ee870fb07b6884d68c10ae8bc19f83a694 b/busybox/busybox_1.35.0.orig.tar.bz2
1cacbe095ef4880ea7879933c8e3c5075d1527cd6fbcb626a9b41e5daefd1a46 b/busybox/busybox_1.35.0-4+deb12u1.debian.tar.xz
0fe5fcd2b83d0465e32ca5cb9d8319e9b6fbf14c9a69abfd7ea905e45fa90b67 u/util-linux/util-linux_2.38.1-5+deb12u3.dsc
60492a19b44e6cf9a3ddff68325b333b8b52b6c59ce3ebd6a0ecaa4c5117e84f u/util-linux/util-linux_2.38.1.orig.tar.xz
d46b85313f536fc4831a69ba3fa2c8160450b5b26c7c5dfafce4f078fe4f205c u/util-linux/util-linux_2.38.1-5+deb12u3.debian.tar.xz
SOURCES
