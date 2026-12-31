# 15. Agents and checks may download dependencies, and nothing else

Date: 2026-12-29. State: accepted.

**Decision.** Package managers in a sandbox reach the official registries of packages through the office. Agents add
dependencies on their own, and the talk at the start no longer asks about it. This changes ADR 2 and 3, which left no
way out but the one to a model.

- `security/packages.rs` acts as HTTP proxy of a sandbox, over a Unix socket. It answers in place of the registry with a
  certificate that only a sandbox trusts, reads the request and asks the registry itself: only GET and HEAD, no query,
  no body, six harmless headers, and only hosts from `[packages]` in the configuration.
- `security/cache.rs` keeps what was downloaded, `security/supplies.rs` one list of all Haskell packages. Only the office
  and a sandbox in which nothing but `cabal update` runs write there.
- Rust, Haskell and uv from the home folder are found and shown read-only (`tools.toolchains`), without `~/.cargo`, which
  can hold credentials.
- Somebody else always reviews a change of a file that lists dependencies.
- A check that fails while a registry does not answer is repeated later and says nothing about the change.

**Why.** Hardly any real project gets by with the standard library, and the office is supposed to work without a person.
Installing everything beforehand would need one.

**Why not a tunnel.** The usual proxy only sees the name of a host, and the first version was one. A test on 2026-12-29
showed that the tunnel to pypi.org also led to python.org: many sites share one delivery network, and it goes by a name
that is encrypted. Anyone can become its customer and collect code there. Hence the certificate of our own. Its keys
exist only in the memory of the office, and no program outside of a sandbox trusts it.

**What remains.** The path of a request reaches the registry, so a hostile program could tell its operator something, but
nobody else. That is why hosts are left out that show their visitors to others (github.com) or that ask others in turn
(proxy.golang.org). A malicious package can run in a sandbox, as any code of an agent can: it sees that one project, but
no key and no home folder. Whoever uses the result later runs it as well, so reviewers look at the names of new
dependencies.

**Consequence.** No dependencies from git repositories or private registries, no Go modules. Rust, Python and Haskell
were tried with the real registries; Maven, Gradle and npm are allowed for, but no build with them was tried to the end.
Compiled dependencies are not shared between checks, because one task could then change what another one is judged with;
large ones cost time in every check. It needs `openssl`, for Java in version 3.2, and for Haskell bubblewrap 0.11.
