# RustFlower

**Decompile JARs, find strings and look up method references in milliseconds.** Trace inheritance and call chains across JARs from your terminal or an AI agent over MCP.

> With 24 workers, [full JAR decompilation](#single-jar-decompilation) took **389 ms** for Jackson Databind (624 class entries) and **456 ms** for Guava (1,968 class entries). Both medians include startup and writing Java files to disk.
>
> Across [241 indexed JARs](#search-across-241-jars), median times for repeated MCP queries were **0.90 ms** for substring search, **0.38 ms** for method references and **1.94 ms** for subtype lookup.

[![Latest release](https://img.shields.io/github/v/release/BeichenDream/RustFlower)](https://github.com/BeichenDream/RustFlower/releases/latest)
[![Written in Rust](https://img.shields.io/badge/language-Rust-ce5928)](Cargo.toml)
[![MCP over stdio and HTTP](https://img.shields.io/badge/MCP-stdio%20%7C%20HTTP-176857)](#ai-agents-with-mcp)
[![No JDK required](https://img.shields.io/badge/runtime-no%20JDK%20required-335e91)](#installation)
[![Apache 2.0](https://img.shields.io/badge/license-Apache--2.0-59636e)](#license)

[Download](#downloads) · [AI agents with MCP](#ai-agents-with-mcp) · [CLI walkthrough](#quick-start) · [MCP tool examples](#mcp-tool-examples) · [Benchmarks](#benchmarks) · [Web routes](#web-route-extraction) · [Workspaces](#workspaces)

Load a directory of JARs, a Spring Boot application or a WAR once per workspace session. RustFlower searches a deduplicated string pool for text and uses a bytecode index to look up call sites. Searches skip decompilation. Open the Java source for just the method you need or inspect the instruction at the reported bytecode offset.

The same executable includes a Rust port of [Vineflower](https://github.com/Vineflower/vineflower), an interactive shell and a [Model Context Protocol (MCP) server](#ai-agents-with-mcp). It bundles the [Java class metadata](resources/runtime.vfr.NOTICE.md) needed for decompilation. No JDK or JVM is required. You can also [match a URL to its handlers](#web-route-extraction) or [export Java source](#export-source).

## Search across 241 JARs

In a [local benchmark](docs/benchmarks/README.md#index-and-search), RustFlower indexed **77,079 class entries in 721 ms** using 24 workers. Query timings start after indexing and include the round trip over MCP stdio.

| Indexed query | Total matches | First query | Repeated query |
| --- | ---: | ---: | ---: |
| [String constants](#fast-string-search) containing `java.lang` | 347 | 4.25 ms | **0.90 ms** |
| [Method references](#exact-and-polymorphic-method-references) to `java.lang.String.length()` | 6,624 | 1.95 ms | **0.38 ms** |
| [Subtypes](#follow-an-inheritance-chain) of `java.lang.Object` | 60,310 | 25.27 ms | **1.94 ms** |

Each request counted all matches and returned up to ten rows. We measured the first query and 100 repeats in each of three runs on Windows 11 using a pre-release build. The table shows medians. The first subtype query can initialize the hierarchy. [Compare both datasets and memory use](#benchmarks).

## AI agents with MCP

[Download RustFlower](#downloads), put it on your `PATH` and choose one client. For stdio, the client starts the server for you.

```sh
# Codex
codex mcp add rustflower -- rustflower --mcp

# Claude Code
claude mcp add --transport stdio rustflower -- rustflower --mcp
```

### Try a search with your agent

From a checkout of this repository, try this prompt with the [sample JAR](tests/data/search/dispatch.jar).

> Use RustFlower MCP to create a workspace called `labels` and load `tests/data/search/dispatch.jar`. Find strings containing `bas` and show which method loads the matching string. Which class inherits that method without overriding it? Compare exact callers with callers through interfaces. Trace a path from `dispatch.Calls.entry` to the implementation and show the bytecode that supports the last hop.

The string `"base"` leads to `Base.label()`. The agent should report **one exact call site and four possible call sites in total**. The [CLI walkthrough](#quick-start) reproduces each step. The [MCP tool examples](#mcp-tool-examples) show the corresponding JSON arguments.

For your own application, give the agent an absolute path on the server and a string you recognize.

> Open a workspace for my service and index all JARs under `/path/to/service`. Find strings containing `Order not found`. For each full string, locate the instructions that load it. Follow callers back up to three hops, including interface calls. Show the JAR, class, method and bytecode offset for each hop. Mark any hop that depends on the runtime type.

<details>
<summary>Other MCP clients, JSON configuration and Streamable HTTP</summary>

For clients that use `mcpServers`, add the following configuration. Use the full executable path if the client cannot find `rustflower`. See the [Codex](https://developers.openai.com/codex/mcp/) and [Claude Code](https://code.claude.com/docs/en/mcp) setup guides for client-specific options.

```json
{
  "mcpServers": {
    "rustflower": {
      "command": "rustflower",
      "args": ["--mcp"]
    }
  }
}
```

To start a Streamable HTTP server, run the following command.

```sh
rustflower --mcp http --host 127.0.0.1 --port 8765
```

Connect your client to `http://127.0.0.1:8765/mcp`. If you already configured stdio, use a different name for the HTTP connection.

```sh
# Codex
codex mcp add rustflower-http --url http://127.0.0.1:8765/mcp

# Claude Code
claude mcp add --transport http rustflower-http http://127.0.0.1:8765/mcp
```

Clients of the same server share the active workspace. Switching workspaces affects all of them. Both transports accept `--workspace NAME` at startup.

</details>

## Quick start

Start the interactive shell from the repository root. The [sample](tests/data/search/DispatchFixture.java) assumes a fresh workspace named `demo`.

```sh
rustflower cli --workspace demo
```

At the `RustFlower [demo]>` prompt, load the sample once. You can replace the path with a directory to index many JARs recursively.

```text
add tests/data/search/dispatch.jar
```

### Fast string search

```text
strings bas
string-refs base
method-source dispatch.Base.label()
```

`strings` searches for a case-sensitive substring. Here it finds `"base"` at constant pool entry `#7` in `dispatch/Base.class`. Pass the **complete value** to `string-refs`. The result points to the instruction that loads `"base"` at offset `0` in `Base.label()`. Only `method-source` requests Java source.

### Exact and polymorphic method references

```text
method-refs dispatch.Base.label()
dispatch-refs dispatch.Base.label()
```

| Command | What it matches | Callers in the sample |
| --- | --- | --- |
| `method-refs` | Instructions that name the requested method directly | `viaBase` |
| `dispatch-refs` | Direct matches plus calls that can reach the implementation through inheritance or interfaces | `viaBase`, `viaContract`, `viaNarrow`, `viaInherited` |

An exact search can return zero hits when callers use an interface. Load the relevant dependencies and use `dispatch-refs` to check those calls. The shell marks inferred matches with `[dispatch]` and preserves the method named in the bytecode.

Use `java.lang.String.length` to search by name across overloads, `java.lang.String.length()` for the no-argument form or `java/lang/String.length()I` for the full JVM descriptor.

### Follow an inheritance chain

```text
subtypes dispatch.Contract --direct --include-interfaces
subtypes dispatch.Contract --include-interfaces
class-info dispatch.Inherited
class-info dispatch.Base
class-info dispatch.Narrow
```

The first query finds the direct subinterface `Narrow`. The second includes indirect descendants. To walk back up, follow the superclass and interfaces shown by `class-info` at each step.

```text
Contract (interface)
└── Narrow (subinterface)
    └── Base (implements Narrow, declares label())
        └── Inherited (inherits label())
            └── Override (overrides label())
```

Run `subtypes dispatch.Contract` to list just the implementing classes. In this sample, `Inherited` has no `label()` declaration of its own. Inspect `Base` for the method body.

### Trace a call chain

```text
chain dispatch.Base.label --polymorphic --max-depth 2
chain dispatch.Calls.entry dispatch.Base.label --polymorphic
method-bytecode dispatch.Calls.viaNarrow
```

With one method, `chain` searches backward for callers up to the specified depth. With two, it finds paths from the first method to the second. The sample has one such path.

```text
Calls.entry → Calls.viaNarrow → Base.label
                               via Narrow.label at bytecode offset 1
```

At offset `1`, `invokeinterface` names `Narrow.label`. The receiver's runtime type determines whether the call reaches `Base.label`.

## MCP tool examples

RustFlower exposes 22 tools over both transports. For a new session, call `current_workspaces` with `{}`. If `current` is `null`, create a workspace or reopen one with `switch_workspace`. Paths are local to the MCP server. Use absolute paths if its working directory differs from yours.

### From a literal to its callers

Pass the JSON in each row as arguments to the named tool. For the sample prompt, run the calls in order.

| Task | MCP tool | Arguments |
| --- | --- | --- |
| Create a workspace | `create_workspace` | `{"name":"labels"}` |
| Index the sample | `add_jar` | `{"path":"tests/data/search/dispatch.jar"}` |
| Find matching constants | `search` | `{"query":{"kind":"strings","value":"bas"}}` |
| Locate instructions using the full value | `search` | `{"query":{"kind":"string_references","value":"base"}}` |
| Find exact method references | `search` | `{"query":{"kind":"method_references","symbol":"dispatch.Base.label()"}}` |
| Include possible interface and inherited calls | `search` | `{"query":{"kind":"dispatch_references","symbol":"dispatch.Base.label()"}}` |
| Find descendants, including subinterfaces | `search` | `{"query":{"kind":"subtypes","owner":"dispatch.Contract","include_interfaces":true}}` |
| Inspect direct parents and declarations | `class_info` | `{"class":"dispatch.Inherited"}` |
| Trace a path between two methods | `find_call_chains` | `{"from":{"symbol":"dispatch.Calls.entry"},"to":{"symbol":"dispatch.Base.label()"},"polymorphic":true,"max_depth":2}` |
| Read the implementation | `method_source` | `{"method":{"symbol":"dispatch.Base.label()"}}` |
| Check the interface call | `method_bytecode` | `{"method":{"symbol":"dispatch.Calls.viaNarrow"}}` |

- **Inheritance.** Add `"direct":true` inside the `subtypes` query for one level. To walk upward, repeat `class_info` for each `parent` and each entry in `interfaces`. Use the declaring class for `method_source`.
- **Call sites.** A reference hit identifies the calling method by `jar`, `entry`, `name` and `descriptor`. Check `pc` for the bytecode offset and `target` for the original operand. When `via_hierarchy` is `true`, the match depends on type resolution.
- **Call paths.** Omit `from` to trace callers backward from `to`. Use `max_depth` to bound the number of calls per path. Check `truncated` before treating a result as complete.
- **Source and instructions.** Check `isError` first, then read `structuredContent.source` or `structuredContent.instructions`. When definitions overlap, reuse the `jar` and `entry` from the same hit, including any nested `!/` separator.
- **Large results.** Add `"scope":{"limit":10}` alongside `query` to return up to ten rows and the full hit count. For the next page, pass `next_offset` back as `scope.offset` with the same query and filters.

<details>
<summary>Workspace, class inspection and web route tools</summary>

> Open the sample JARs, find the controller for GET /books/42, list the interceptors in order and show me the method body. Tell me which registrations depend on an active profile.

| Question or action | Tool and arguments |
| --- | --- |
| Which workspace am I in? | `current_workspaces {}` |
| Show recent workspaces | `list_workspaces {"limit":5}` |
| Reopen the sample workspace | `switch_workspace {"name":"labels"}` |
| Load the sample JARs recursively | `add_jar {"path":"tests/data/search"}` |
| Which JARs and SHA-256 hashes did I load? | `list_jars {}` |
| Recheck the loaded files for changes | `refresh_workspace {}` |
| Show Spring request handlers | `list_routes {"framework":"spring","kind":"handler"}` |
| What handles this request? | `match_url {"url":"/books/42","method":"GET"}` |
| Find the class | `list_classes {"name":"BookController"}` |
| Inspect modifiers, fields and parent types | `class_info {"class":"mvc.BookController"}` |
| List declared methods and descriptors | `list_methods {"class_name":"mvc.BookController"}` |
| Where is this interface used, including signatures? | `type_uses {"owner":"dispatch.Contract"}` |
| Read the controller source | `get_class {"entry":"mvc/BookController.class"}` |
| Decompile a class directly from a file | `decompile_class {"input":"tests/data/search/book-mvc.jar","class":"mvc.BookController"}` |
| Read just the matching method | `method_source {"method":{"symbol":"mvc.BookController.get()"}}` |
| Check the instructions | `method_bytecode {"method":{"symbol":"mvc.BookController.get()"}}` |
| What does the method call? | `calls_from {"from":{"symbol":"mvc.BookController.get()"}}` |
| Trace callers up to two hops away | `find_call_chains {"to":{"symbol":"dispatch.Base.label()"},"polymorphic":true,"max_depth":2}` |
| Unload one input by its ID | `remove_jar {"jar":0}` |

When a directory contains multiple applications, `match_url` groups results by application. Add `jar` to focus on one input.

</details>

### Export JARs from an agent

Call `decompile_jars` with a single JAR or a directory. This tool works without a search workspace.

```json
{
  "input": "tests/data/search",
  "output_dir": "out/sources",
  "skip_public_libraries": false
}
```

Each JAR gets a new directory at its relative path, such as `out/sources/dispatch.jar/dispatch/Base.java`. An existing per-JAR output directory is reported as a failure for that input. Check `succeeded`, `partial`, `failed`, `skipped` and `scan_errors` before using the export.

Set `skip_public_libraries` to `true` to skip archives confirmed public by the local SHA-1 cache. Add `"public_library_lookup":true` to query repositories for unknown hashes. Both switches default to off. Unconfirmed archives are still decompiled.

## Installation

### Downloads

Choose your operating system and CPU architecture. These links follow the [latest stable release](https://github.com/BeichenDream/RustFlower/releases/latest). For older builds and pre-releases, see [all releases](https://github.com/BeichenDream/RustFlower/releases).

| Platform | x64 (Intel / AMD) | ARM64 |
| --- | --- | --- |
| Windows | [Windows x64](https://github.com/BeichenDream/RustFlower/releases/latest/download/rustflower-windows-x64.tar.gz) | [Windows ARM64](https://github.com/BeichenDream/RustFlower/releases/latest/download/rustflower-windows-arm64.tar.gz) |
| Linux (static musl) | [Linux x64](https://github.com/BeichenDream/RustFlower/releases/latest/download/rustflower-linux-musl-x64.tar.gz) | [Linux ARM64](https://github.com/BeichenDream/RustFlower/releases/latest/download/rustflower-linux-musl-arm64.tar.gz) |
| macOS | [Intel Mac](https://github.com/BeichenDream/RustFlower/releases/latest/download/rustflower-macos-x64.tar.gz) | [Apple silicon](https://github.com/BeichenDream/RustFlower/releases/latest/download/rustflower-macos-arm64.tar.gz) |

Each `.tar.gz` contains one executable (`rustflower.exe` on Windows, `rustflower` elsewhere) and `runtime.vfr.NOTICE.md`. Extract it, keep the notice and add the executable's directory to your `PATH`.

<details>
<summary>Extract and verify the executable</summary>

On Windows x64, open PowerShell in the download directory. Change `x64` to `arm64` for Windows on Arm.

```powershell
New-Item -ItemType Directory -Force .\rustflower
tar -xzf .\rustflower-windows-x64.tar.gz -C .\rustflower
.\rustflower\rustflower.exe --version
```

On Linux or macOS, replace the example filename with the one you downloaded.

```sh
mkdir -p rustflower-bin
tar -xzf rustflower-linux-musl-x64.tar.gz -C rustflower-bin
./rustflower-bin/rustflower --version
```

</details>

### From source

Install [rustup](https://rustup.rs/) and a native linker. From the repository root, [install the executable with Cargo](https://doc.rust-lang.org/cargo/commands/cargo-install.html). The repository pins the Rust toolchain in [rust-toolchain.toml](rust-toolchain.toml).

```sh
cargo install --locked --path . --bin rustflower
rustflower --version
```

For a local build, run `cargo build --release --locked --bin rustflower`. The executable goes into `target/release/`.

### Publishing a release

Push a new version tag such as `v1.0.0` or `1.0.0` to run the [release workflow](.github/workflows/release.yml). It builds and tests all six archives before publishing them together. A tag such as `v1.1.0-rc.1` creates a pre-release and leaves the stable download links unchanged. Release binaries report the tag version without its optional `v` prefix.

## Benchmarks

### Indexing and search latency

Loading and indexing took **100.5 ms** for the six public JARs and **721.0 ms** for a separate local set of 241 JARs containing 77,079 class entries. The server used 24 indexing workers. Each search requested ten results over stdio. Repeated timings use 100 calls per query per run.

| Query | 6 JARs first | 6 JARs repeated | 241 JARs first | 241 JARs repeated |
| --- | ---: | ---: | ---: | ---: |
| Subtypes of `java.lang.Object` | 2.22 ms | 0.30 ms | 25.27 ms | 1.94 ms |
| Calls to `java.lang.String.length()` | 0.38 ms | 0.19 ms | 1.95 ms | 0.38 ms |
| Strings containing `java.lang` | 0.87 ms | 0.20 ms | 4.25 ms | 0.90 ms |

### Single-JAR decompilation

With 24 workers, **five of six JARs had a median decompilation time under one second**. Times ranged from **389 ms** for Jackson Databind to **1,159 ms** for Commons Math.

Across the six inputs, a pre-release build of RustFlower ran **2.99–3.60× faster with one worker** and **6.61–13.22× faster with 24 workers** than Java Vineflower 1.12.0. Each figure is the median of three fresh processes on Windows 11 with a Core Ultra 9 275HX. Each process decompiled one JAR. Timing includes startup and writing files.

![Wall time and peak working set for each of six JARs with 24 workers](docs/benchmarks/single-jar.svg)

<details>
<summary>Show all timings, speedups and peak memory by JAR</summary>

Speedup is median Vineflower time divided by median RustFlower time. Peak memory covers the entire process, including the JVM for Vineflower.

**24 decompiler workers**

| Input | RustFlower | Vineflower | Speedup | RustFlower peak | Vineflower peak |
| --- | ---: | ---: | ---: | ---: | ---: |
| Commons Math 3.2 | 1,159 ms | 7,659 ms | **6.61×** | 160.4 MiB | 8,468.2 MiB |
| Guava 28.2-jre | 456 ms | 4,400 ms | **9.66×** | 116.8 MiB | 3,156.5 MiB |
| Jackson Databind 2.9.8 | 389 ms | 3,522 ms | **9.05×** | 86.5 MiB | 2,655.9 MiB |
| JD-GUI 1.6.6 | 776 ms | 10,258 ms | **13.22×** | 148.5 MiB | 5,977.7 MiB |
| Log4j Core 2.17.0 | 403 ms | 3,880 ms | **9.62×** | 84.9 MiB | 2,716.6 MiB |
| Lucene Core 7.7.0 | 873 ms | 7,675 ms | **8.79×** | 117.5 MiB | 6,096.4 MiB |

**One decompiler worker**

| Input | RustFlower | Vineflower | Speedup | RustFlower peak | Vineflower peak |
| --- | ---: | ---: | ---: | ---: | ---: |
| Commons Math 3.2 | 5.310 s | 17.523 s | **3.30×** | 81.4 MiB | 5,289.5 MiB |
| Guava 28.2-jre | 3.095 s | 9.254 s | **2.99×** | 41.1 MiB | 2,155.1 MiB |
| Jackson Databind 2.9.8 | 1.995 s | 7.174 s | **3.60×** | 31.1 MiB | 1,971.4 MiB |
| JD-GUI 1.6.6 | 6.099 s | 19.969 s | **3.27×** | 56.8 MiB | 3,180.0 MiB |
| Log4j Core 2.17.0 | 2.254 s | 7.721 s | **3.43×** | 41.6 MiB | 1,978.0 MiB |
| Lucene Core 7.7.0 | 5.820 s | 18.244 s | **3.13×** | 45.9 MiB | 3,131.7 MiB |

RustFlower produced byte-identical Java files at both worker counts. Both engines wrote the same set of Java paths. Vineflower emitted one decompilation failure marker on Lucene in each run. RustFlower emitted none. The benchmark did not test recompilation.

</details>

### Batch export

RustFlower's MCP `decompile_jars` exported **6 JARs containing 8,265 class entries** into separate directories. The first server wrote 4,231 Java files per request. All six archives succeeded in all nine requests. The server processed one JAR at a time with up to 24 workers inside each JAR.

| Call in the same server | Wall time | Class entries/s | Peak so far | Resident after reply | Private resident |
| --- | ---: | ---: | ---: | ---: | ---: |
| First | 2.90 s | 2,849 | 165.4 MiB | 65.9 MiB | 45.4 MiB |
| Second | 3.07 s | 2,696 | 192.8 MiB | 133.5 MiB | 97.1 MiB |
| Third | 3.24 s | 2,552 | 196.5 MiB | 140.0 MiB | 105.3 MiB |

Each row is the median across three fresh servers. The first call starts after MCP initialization. Later calls reuse the server and write to new directories. For independent exports, use `decompile_jars`. Passing multiple top-level JARs to one CLI invocation shares class state and disables class-level parallelism.

For a separate local collection of **241 JARs** (77,079 class entries), the median of three independent export requests was **58.06 s**. Peak working set was **833.0 MiB**. After the reply, the server held **239.6 MiB** resident, including **220.2 MiB** private. All three runs reported **238 successful and 3 partial exports**, with no failures or skips. A partial export contains output and at least one logged decompilation error.

### Resident memory

These measurements use fresh search workspaces, separate from the export tests. **Resident** is its current Windows working set, including mapped pages. **Private** is the portion unique to the process (USS). All values are in MiB.

| Server state | 6 JARs resident | 6 JARs private | 241 JARs resident | 241 JARs private |
| --- | ---: | ---: | ---: | ---: |
| Empty workspace | 11.8 | 1.7 | 11.8 | 1.7 |
| After loading | 20.4 | 4.4 | 99.5 | 36.7 |
| After the first hierarchy query | 22.2 | 6.0 | 99.0 | 37.5 |
| After 303 searches | 24.6 | 6.4 | 111.9 | 38.2 |
| After switching to an empty workspace | 16.4 | 4.4 | 27.7 | 15.5 |

See the [measurement method and input hashes](docs/benchmarks/README.md), [72 single-JAR runs](docs/benchmarks/single-jar.csv) and [MCP samples](docs/benchmarks/mcp.csv).

## Terminal

### Export source

Choose an input and a fresh output directory.

```sh
rustflower --folder app.jar out
rustflower --folder Example.class out/class
rustflower --thread-count=1 --folder app.jar out/app
rustflower --packaged-apps --folder service.jar out/service
rustflower --packaged-apps --folder shop.war out/shop
rustflower --packaged-apps --folder exploded-shop out/exploded
```

`--packaged-apps` recognizes Spring Boot and WAR layouts, including nested libraries. It uses cached public-library matches by default. Add `--public-library-lookup` to opt into online SHA-1 queries. The search shell and MCP detect packaged applications automatically when indexing.

If a method cannot be decompiled, its source includes the failure reason and available bytecode as comments by default. Use `rustflower --help` to see the decompiler options.

### Explore an index

Run `rustflower cli` to select a workspace with the arrow keys or type a name. Tab completes commands. Up, Down and Ctrl+R search this session's history. Each command prints its elapsed time.

| Task | Shell command |
| --- | --- |
| Load an entire directory | `add tests/data/search` |
| Find a class by substring or qualified prefix | `classes Book` · `classes mvc.Book` |
| Inspect modifiers, fields and methods | `class-info dispatch.Base` · `methods dispatch.Base` |
| Decompile a class | `source dispatch.Base` |
| Find a string, then its exact uses | `strings bas` · `string-refs base` |
| Find exact or possible callers | `method-refs dispatch.Base.label()` · `dispatch-refs dispatch.Base.label()` |
| Find subclasses and implementations | `subtypes dispatch.Contract` |
| Include uses in signatures and annotations | `type-uses dispatch.Contract` |
| List outgoing calls | `calls-from dispatch.Calls.entry` |
| Trace all callers within two hops | `chain dispatch.Base.label --polymorphic --max-depth 2` |
| Show help for one command | `help chain` |

Use `--jar` to restrict the results to one input when class names collide. Hierarchy searches still use all loaded inputs to resolve types.

## Web route extraction

RustFlower extracts routes while indexing class files and configuration. It does not start the application or send requests. Use `routes` to search declarations and `url` (alias of `match-url`) to match a concrete request. In MCP, use `list_routes` and `match_url`.

Try the [Spring MVC fixture](tests/data/search/BookMvc.java) in an empty workspace.

```text
add tests/data/search/book-mvc.jar
routes --framework spring --kind handler
routes --kind interceptor
url /books/42 --method GET
method-source mvc.BookController.get
```

The match for `GET /books/42` includes six interceptor registrations and one controller. `Books` appears twice because the application registers it with two matching patterns and different priorities.

```text
First → Books → Locale → Zeta → Alpha → Books → BookController.get()
```

`Preview` is listed separately because it depends on a Spring profile. To inspect an application deployed under `/shop`, use `url /shop/books/42 --context-path /shop --method GET`. For an exploded WAR, add the application root so the index includes `WEB-INF/web.xml`, classes and dependency JARs.

In that same workspace, try two more [fixtures](tests/data/search). The examples assume the first JAR was assigned ID 0. Use the IDs shown by `jars` if yours differ.

```text
add tests/data/search/book-routes.jar
url /read --method GET --jar 1
add tests/data/search/book-security.jar
routes --framework spring-security --kind security_chain --jar 2
url /books/new --method GET --jar 2
```

For `/read`, `BookFilter` applies through its servlet-name mapping to `BookServlet`. For `/books/new`, the higher-priority `/books/**` chain wins over the exact path. Its explicit filters run in the order `Earlier → Early → Middle → Late`.

### Supported frameworks and declarations

Use the names in the first column with `routes --framework` or the MCP `framework` field.

| Framework selector | What RustFlower can extract |
| --- | --- |
| `spring` | Spring MVC and WebFlux request mappings, composed annotations, controller HTTP exchanges, functional routes with constant paths, MVC XML mappings, resources and views |
| `spring` with `--kind interceptor` | `addInterceptors`, include and exclude patterns, `order`, XML `mvc:interceptors` and `MappedInterceptor` |
| `servlet` | `javax` and `jakarta` `@WebServlet` and `@WebFilter`, `web.xml`, `web-fragment.xml`, `ServletContext` registrations, URL and servlet-name filter mappings |
| `spring-boot` | `FilterRegistrationBean`, `ServletRegistrationBean`, automatically registered filters, `setOrder` and supported `@Order` declarations |
| `spring-security` | Servlet `SecurityFilterChain` beans, `securityMatcher`, chain `@Order` and explicit `addFilter`, `addFilterBefore`, `addFilterAfter` and `addFilterAt` calls |
| `jaxrs` | `javax` and `jakarta` `@Path`, HTTP verbs, custom HTTP methods and application paths, including Jersey and RESTEasy applications |
| `struts1`, `struts2` (`st2`) | Struts XML, action and namespace annotations, and common `.action` URLs |
| `micronaut`, `quarkus` | Controller methods and reactive routes, including base paths |
| `armeria`, `jooby`, `solon`, `nutz`, `jfinal` | Annotated routes, controller prefixes, action conventions and supported direct registrations |
| `javalin`, `spark`, `vertx`, `helidon`, `undertow`, `ratpack`, `httpserver` | Code-defined routes with constant paths, handler registrations and JDK HTTP server contexts |
| `vaadin`, `websocket`, `play` | View routes and aliases, server endpoints, `conf/routes` and `.routes` files |
| `cxf`, `jaxws` | CXF endpoints in Spring XML and endpoints in `sun-jaxws.xml` |
| `gateway`, `zuul` | Spring Cloud Gateway path and method predicates and Zuul inbound paths in YAML or properties files |

Filter results with `--kind` or the MCP `kind` field. Supported values are `handler`, `servlet`, `filter`, `interceptor`, `security_chain`, `security_filter`, `action`, `websocket`, `resource`, `view`, `endpoint`, `proxy` and `registration`.

### Reading a match

- **Follow the request by application.** Inspect filters, the selected servlet, MVC interceptors and controller candidates. A `registration` points to the code that installs a route when RustFlower cannot resolve its callback.
- **Check the order.** Spring Security selects the first matching chain by priority. Only explicitly registered filters appear inside that chain. A `?` in the shell or a `null` order in MCP means the relative order is uncertain.
- **Check runtime conditions.** Profiles, conditional beans and custom matchers can change the result. Dynamic paths may be missing. In MCP, check the conditional lists, `filter_order_known`, `interceptor_order_known` and `warnings` before describing the sequence.

## Workspaces

A workspace saves input paths and stable IDs under `~/.rustflower/workspaces`. The temporary, memory-mapped indexes are rebuilt in parallel when the workspace opens and removed when it closes. Keep the original archives available.

- `add` accepts JARs, Spring Boot fat JARs, WARs and directories. Directory scans recurse into subdirectories and detect exploded `BOOT-INF/classes` and `WEB-INF/classes` roots. The default worker count follows the available logical CPUs.
- Run `jars` for IDs and paths. The MCP tool `list_jars` also returns each archive’s SHA-256. Adding the same path again reuses its ID. Changed contents trigger a rebuild. Use `refresh` to check existing inputs or `refresh path/to/lib` to rescan a directory.
- Use `workspaces` for the five most recently opened names, `workspace NAME` to switch and `current-workspace` to check the selection. Close the current process before opening the same workspace from a different process.
- Existing workspaces under `~/.vineflower/workspaces` open in place. A same-named workspace in the new directory takes precedence. Both public-library caches are read by default. New answers go to `~/.rustflower/public-libraries.tsv` unless you set `--library-cache`.

## License

RustFlower is licensed under [Apache-2.0](https://www.apache.org/licenses/LICENSE-2.0). The embedded OpenJDK class metadata has a [separate notice](resources/runtime.vfr.NOTICE.md).
