<!-- omit in toc -->
# Contributing to SRI (Stratum V2 Reference Implementation)

First off, thanks for taking the time to contribute! ❤️

All types of contributions are encouraged and valued. See the [Table of Contents](#table-of-contents) for different ways to help and details about how this project handles them. Please make sure to read the relevant section before making your contribution. It will make it a lot easier for us maintainers and smooth out the experience for all involved. The community looks forward to your contributions. 🎉

> And if you like the project, but just don't have time to contribute, that's fine. There are other easy ways to support the project and show your appreciation, which we would also be very happy about:
> - Star the project
> - Tweet about it
> - Refer this project in your project's readme
> - Mention the project at local meetups and tell your friends/colleagues

<!-- omit in toc -->
## Table of Contents

- [I Have a Question](#i-have-a-question)
- [What Should I Know Before I Get Started](#what-should-i-know-before-i-get-started)
  - [Important Resources About SRI](#important-resources-about-sri)
  - [Project Communications](#project-communications)
- [I Want To Contribute](#i-want-to-contribute)
  - [Project Structure](#project-structure)
  - [Contribution workflow](#contribution-workflow)
  - [Changes that break sv2-apps](#changes-that-break-sv2-apps)
  - [Versioning and public dependencies](#versioning-and-public-dependencies)
  - [Your First Code Contribution](#your-first-code-contribution)
  

## I Have a Question

> If you want to ask a question, we assume that you have read the documentation available at [stratumprotocol.org/docs](https://stratumprotocol.org).

Best way to ask a question is to hop onto our community [Discord](https://discord.com/invite/fsEW23wFYs). Two most suitable places to post a question are:
- #newbies-qs and
- #dev, for technical questions, suitable for developers building on top of SRI, or contributing to it.

If you then still feel the need to ask a question and need clarification, we recommend the following:

- Open an [Issue](https://github.com/stratum-mining/stratum/issues/new).
- Provide as much context as you can about what you're running into.
  
We will then take care of the issue as soon as possible.

## What Should I Know Before I Get Started

### Important Resources About SRI

In order to have a better overview about what SRI covers, have a look at the following resources before getting started with contributions.

  - Stratum V2 Protocol [Specifications](https://github.com/stratum-mining/sv2-spec). 
    - Studying SV2 specs can take some time and requires effort, but it's the best way to properly understand what SV2 is about and how it's composed.
  - SRI [Getting-started](https://stratumprotocol.org/getting-started/) guide.
    - This can be explored in the meantime of SV2 protocol study, so that it can help getting a general overview about SV2. Moreover, it's the best way to really understand how SRI project is built on. 
  - Stratum V2 [Master Degree Thesis](https://github.com/GitGab19/Stratum-V2-Master-Degree-Thesis) (by [@gitgab19](https://github.com/GitGab19/)).
    - This resource can be useful to get some knowledge about Bitcoin mining, pooled mining protocols history, and Stratum V2.  
  - Stratum V2 Explained - [Videos Playlist](https://www.youtube.com/playlist?list=PLZXAi8dsUIn0GmElOcmqUtgA5psfFIZoO) (by [@plebhash](https://github.com/plebhash)). 
    - This is a series of videos explaining Stratum V2 in depth, which cover the aforementioned topics.

### Project Communications

Most project communications happen in our [Discord](https://discord.gg/fsEW23wFYs) server. Communications related to general development typically happen under [dev](https://discord.com/channels/950687892169195530/958814900770205739) channel.

Discussion about specific codebase work happens in GitHub [issues](https://github.com/stratum-mining/stratum/issues/) and on [pull requests](https://github.com/stratum-mining/stratum/pulls/).

Our dev calls are scheduled every Tuesday at 16:00 UTC. You can see them in the sidebar under Events on Discord and subscribe to them to be notified.

## I Want To Contribute
> When contributing to this project, you must agree that you have authored 100% of the content, that you have the necessary rights to the content and that the content you contribute may be provided under the project license.

### Project Structure
It's possible to contribute to SRI opening PRs on three different repositories:
  - [Stratum V2 Reference Implementation](https://github.com/stratum-mining/stratum)
    - This repo contains our implementation of the SV2 specs, written in Rust.
  - [Stratum V2 Specifications](https://github.com/stratum-mining/sv2-specs)
    - This repo contains the entire SV2 protocol specifications.
  - [SRI website - stratumprotocol.org](https://github.com/stratum-mining/stratumprotocol.org)
    - This repo manages our website, containing docs, specs, and getting-started guides.

### Contribution workflow

The SRI project follows an open contributor model, where anyone is welcome to contribute through reviews, documentation, testing, and patches. Follow these steps to contribute:

1. **Fork the Repository**

2. **Create a Branch**

3. **Make Your Changes**

    These guidelines should be kept in mind:
    - When touching Rust code, make sure the changes have corresponding Rustdocs. Be concise and avoid unnecessary verbosity.
    - When adding or modifying features, check whether some corresponding documentation on .md files needs to be updated accordingly.
    - Make sure to run `cargo test`, `cargo clippy`, and `cargo fmt` on your changes.

4. **Commit Your Changes**

    These guidelines should be kept in mind:
    - Progressive commit history, with clear separation of concerns.
    - Avoid individual commits that address specific review findings, which breaks commit history cohesion. Always fold review findings into the original commit.
    - Commit messages should provide a clear and concise explanation of the solution's rationale.
    - If the specific commit closes some specific github issue, include the issue URL in the commit message.
    - If possible, sign your commits with your GPG key.
    - Writing style: [chris.beams.io/posts/git-commit](https://chris.beams.io/posts/git-commit/)
    - Structure: [conventionalcommits.org](https://www.conventionalcommits.org/)

5. **Submit a Pull Request**

    Once you're satisfied with your changes, submit a pull request to the original SRI repository. Provide a clear and concise description of the changes you've made. If your pull request addresses an existing issue, reference the issue number in the description. In order to contribute to the protocol implementation, every PR must be opened against `main` branch. The one exception is the backport of a fix to a release branch, which follows the fix once it is merged on `main` (see [RELEASE.md](RELEASE.md)).

6. **Review and Iterate**

7. **Merge and Close**

    Once your pull request has been approved and all discussions have been resolved, a project maintainer will merge your changes into the `main` branch. Your contribution will then be officially part of the project. The pull request will be closed, marking the completion of your contribution.

### Changes that break sv2-apps

[`sv2-apps`](https://github.com/stratum-mining/sv2-apps) builds against the `main` branch of this repository, through the `stratum-core` crate. The Integration Tests workflow runs the `sv2-apps` integration tests against every PR opened here, so a PR that breaks an API `sv2-apps` uses fails Integration Tests until it is paired with a companion PR on `sv2-apps`:

1. Open a companion PR on `sv2-apps` that adapts the applications to your change. It needs a temporary commit that builds `stratum-core` from your branch; see [Companion PRs for stratum changes](https://github.com/stratum-mining/sv2-apps/blob/main/CONTRIBUTING.md#companion-prs-for-stratum-changes) on the `sv2-apps` contributing guide.
2. Add the following line to the description of your PR here, written exactly like this, with the number of the companion PR:

    ```
    companion https://github.com/stratum-mining/sv2-apps/pull/<number>
    ```

    Integration Tests searches the PR description for this line and runs the integration tests of that PR. Without it, or with any other wording, it runs the ones on `sv2-apps` `main`, which do not build against your change. Adding or changing the line re-runs the tests. A push to the companion PR does not, so push here again or ask a maintainer to re-run the job. An edit of the description that leaves the line as it is starts a run that skips the tests and still reports success, so that run is not a result.
3. Add the reciprocal line, `companion https://github.com/stratum-mining/stratum/pull/<number>`, to the description of the companion PR.

Integration Tests has to pass on both PRs before either of them is merged. A run here that started before the last push to the companion PR does not count. The PR here is merged first. The temporary commit is then dropped from the companion PR and its `Cargo.lock` is updated to the new `main` of this repository, and the companion PR is merged right after.

### Versioning and public dependencies

Whenever submitting a PR that modifies some crate, it's up to the contributor to make sure the versioning of this crate remains sane. The main factors to take into account are:

1. According to SemVer 2.0.0 and the modifications on this PR, what kind of version bump does this crate deserve?
2. Avoiding redundant version bumps:
   - Has the version of crate already been bumped on this repo since the newest release tag?
   - If yes, do the changes introduced by this PR require a larger bump than the one already made?
3. Keeping sanity across dependency chains:
   - Which other crates on this repo depend on this crate?
   - Amongst them, are there types from this crate exposed on their public APIs?

Factors 1 and 2 are partially enforced via CI (but enforcement via PR review is still encouraged):
- `cargo semver-checks` fails when the public API of a crate changed more than its version bump allows. On `main` the baseline is the newest release tag; on a release branch it is the latest version published on crates.io.

  With Rust 1.85.0 and `cargo-semver-checks` 0.37.0 installed, run the same checks as CI from the repository root.

  ```sh
  git fetch --tags
  RUSTUP_TOOLCHAIN=1.85.0 ./scripts/check-semver.sh
  ```

  The script defaults to `main`. For a backport, append the target branch (e.g. `release/v1.13.0`) to the command.

- `scripts/check-version-bumps.sh` fails when a crate has changes on the PR while its version is not above the highest version ever published on crates.io. On `main`, a version carried by a release tag counts as published too. Run `./scripts/check-version-bumps.sh origin/main` locally to check your branch before opening a PR, after fetching the release tags.

Factor 3 must be fully enforced via PR reviews.

Factor 2 is about avoiding redundant version bumps. Since crates are only published to crates.io periodically (during global release), maybe other PRs already bumped this crate version.

A release candidate is a release tag like any other (see [RELEASE.md](RELEASE.md)). It carries the versions its release is going to publish, so once a candidate is cut, a PR to `main` that modifies a crate bumps it above the candidate's version, even though that version is not on crates.io yet: the change ships in the release after that one.

Factor 3 is about keeping sanity across dependency chains. If a crate only uses a dependency internally, updating that dependency does not automatically require an incompatible version bump for the dependent crate. However, if a dependency appears in the dependent crate's public API, then changing that dependency to an incompatible version also changes the dependent crate's public API.
Either way the dependent crate needs some bump: an incompatible bump of a dependency invalidates the `version` requirement declared on the dependent crate's manifest, and once that manifest is updated CI requires the dependent crate to be bumped as well.

Public API exposure includes, but is not limited to:
- re-exports;
- public function or method arguments and return types;
- public trait method signatures;
- public enum variant payloads;
- public struct fields;
- public type aliases and associated types.

For crates that are already `1.0.0` or above, an incompatible version bump means a MAJOR bump. For `0.x.y` crates, an incompatible version bump usually means a MINOR bump, for example `0.2.3 -> 0.3.0`. A PATCH bump on a `0.x.y` crate is still treated as compatible within the same minor line, for example `0.2.3 -> 0.2.4`.

For a visual representation of the dependency hierarchy of the different Rust crates, see the [DEPENDENCIES.md](DEPENDENCIES.md) file.

### Your First Code Contribution
>In order to contribute, a basic learning about git and github is needed. If you're not familiar with them, have a look at https://docs.github.com/en/get-started/start-your-journey/git-and-github-learning-resources to dig into and learn how to use them.

Unsure where to begin contributing to SRI? You can start by looking through `good first issue` and `help wanted` issues:

* [Good first issue](https://github.com/stratum-mining/stratum/issues?q=is%3Aopen+is%3Aissue+label%3A%22good+first+issue%22) are issues which should only require a few lines of code, and a test or two.
* [Help wanted](https://github.com/stratum-mining/stratum/issues?q=is%3Aopen+is%3Aissue+label%3A%22help+wanted%22) - issues which should be a bit more involved than `good first issue` issues.

Another way to better understand where to focus your contribution is by looking at our roadmap: https://github.com/orgs/stratum-mining/projects/5
