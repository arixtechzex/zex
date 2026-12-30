# A program with two packages

`app` needs two packages from git: `tabular` is only Zex, `checksum` brings a C
file. `app/zex.lock` has the commit and the hash of each, so everybody builds
the same.

`https://example.com` has no packages. `repos.sh` makes the repositories from
`packages/` on this machine and tells git to take them from there:

```sh
sh repos.sh /tmp/demo
export GIT_CONFIG_GLOBAL=/tmp/demo/gitconfig ZEX_HOME=/tmp/demo/home
cd app
zex run
zex build --locked --offline   # the packages are at hand now
zex check --strict             # which packages have `unsafe`
```

In a project of your own, `zex add https://host/name --tag v1.2.0` writes both files.
