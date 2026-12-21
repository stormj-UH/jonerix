#!/bin/sh
set -eu
a=$(uname -m)
mkdir -p /var/mail /home
test -s /etc/shadow || pwconv
test -s /etc/gshadow || grpconv
useradd -m -s /bin/sh fixture
printf 'fixture:TempTestAcct-187!\n' |chpasswd
cp /etc/passwd /tmp/passwd.saved
cp /etc/shadow /tmp/shadow.saved
printf '\n# saved local policy\n' >>/etc/login.defs
jpkg-local install /out/"$a"/shadow-4.20.5-"$a".jpkg --allow-unsigned
cmp /etc/passwd /tmp/passwd.saved
cmp /etc/shadow /tmp/shadow.saved
grep 'saved local policy' /etc/login.defs
for b in passwd chsh chfn chage gpasswd newgrp newuidmap newgidmap;do
    test "$(stat -c '%a %u' /bin/shadow-$b)" = '4755 0'
done
for b in expiry logoutd groupmems shadow-expiry shadow-logoutd;do
    test ! -e /bin/$b && test ! -L /bin/$b || exit 1
done
test "$(stat -c %a /etc/shadow)" = 600
test "$(stat -c %a /etc/gshadow)" = 600
useradd -m -s /bin/sh fresh
printf '%s\n' 'fresh:temporary-fixture-931!' |chpasswd
grep -q '^fresh:\$6\$' /etc/shadow
cp /etc/shadow /tmp/before-lock
usermod -L fresh
grep -q '^fresh:!\$6\$' /etc/shadow
usermod -U fresh
cmp /etc/shadow /tmp/before-lock
groupadd fixture_grp
usermod -a -G fixture_grp fresh
id fresh |grep fixture_grp
chage -M 31 fresh
grep -q '^fresh:[^:]*:[^:]*:[^:]*:31:' /etc/shadow
userdel -r fresh
groupdel fixture_grp
if grep -q '^fresh:' /etc/shadow; then exit 1;fi
echo "PASS shadow upgrade, account data, file modes, lock and unlock, expiry and groups $a"
