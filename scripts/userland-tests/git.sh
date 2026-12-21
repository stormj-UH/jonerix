#!/bin/sh
set -eu
arch=$(uname -m)
jpkg-local install /out/"$arch"/gitredoxide-1.0.24-"$arch".jpkg --allow-unsigned
test "$(readlink /bin/git)" = gitredoxide
gitredoxide --version
cd /tmp
mkdir sample
cd sample
git init
git config user.name 'Test User'
git config user.email 'test@example.invalid'
printf 'one\n' > note
git add
test -z "$(git ls-files)"
git add note
git commit -m one
one=$(git rev-parse HEAD)
git checkout -b other
printf 'two\n' >> note
git add note
git commit -m two
two=$(git rev-parse HEAD)
git checkout -b target "$one"
git cherry-pick -x "$two"
grep -q two note
git log -1 --format=%B |grep -F "$two"
git revert --no-edit HEAD
test "$(cat note)" = one
git status --porcelain >/tmp/status
test ! -s /tmp/status
echo "PASS Gitredoxide init, empty add, checkout, cherry-pick, revert and clean tree $arch"
