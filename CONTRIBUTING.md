# Contributing to GoSync

Thank you for helping! Everything goes to **`master`**. It is always the next
version, and the [README](README.md) and the [changelog](CHANGELOG.md) say which
one that is.

## Send a change

1. **Open an [issue](https://github.com/hschauhan/gosync/issues) first,** or find
   the one that is there. For something new, please wait until we have agreed on
   it, so that your work is not in vain.
2. **Make a branch from `master`.** One branch for one issue.
3. **Write a test** that fails without your change. GoSync handles other
   people's files, so please also think of what could go wrong.
4. **Add a line to the changelog,** under "What's new" or "What's fixed", with
   the number of the issue.
5. **Check it:**

   ```
   cargo fmt --all --check
   cargo test --workspace
   ```

6. **Open a pull request to `master`.** Write `Fixes #123` in the commit message,
   and sign it off with `git commit -s`.

Pull requests are added with "Rebase and merge", so every commit stays in the
history. Please make each one a complete step with a clear message. If `master`
has moved on, rebase your branch. Do not merge `master` into it.

Never put your Google client secret or any sign-in data into an issue, a commit
or a test.

## How a release is made

1. A pull request "Release 1.0.0-alpha.3" puts the date into the changelog and
   the new version into the README.
2. The tag `v1.0.0-alpha.3` goes on that commit. The packages are built from the
   tag, and it never changes.
3. The very next commit is "Start 1.0.0-alpha.4". It raises the version number
   and begins a new entry in the changelog. Nothing else is merged between the
   release and this commit.

So everything between a "Start" and the tag is part of that version.

Big work stays on its own branch until it is ready. An old version gets a branch
of its own only if it needs a fix and `master` has already moved on.
