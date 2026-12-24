<h1 align="center">RustFlower</h1>

<p align="center">
  <strong>A Java decompiler and JVM bytecode search engine for developers and AI agents.</strong><br>
  Find the method behind a URL, follow calls across JARs, and check the generated source against the bytecode.
</p>

<p align="center">
  <a href="https://github.com/BeichenDream/RustFlower/releases/latest"><img src="https://img.shields.io/github/v/release/BeichenDream/RustFlower" alt="Latest release"></a>
  <a href="Cargo.toml"><img src="https://img.shields.io/badge/language-Rust-ce5928" alt="Written in Rust"></a>
  <a href="#agents"><img src="https://img.shields.io/badge/MCP-stdio%20%7C%20HTTP-176857" alt="MCP over stdio and HTTP"></a>
  <a href="#installation"><img src="https://img.shields.io/badge/runtime-no%20JDK%20required-335e91" alt="No JDK required"></a>
  <a href="#license"><img src="https://img.shields.io/badge/license-Apache--2.0-59636e" alt="Apache 2.0"></a>
</p>

<p align="center">
  <a href="#downloads">Downloads</a> ·
  <a href="#installation">Install</a> ·
  <a href="#quick-start">Quick start</a> ·
  <a href="#benchmarks">Benchmarks</a> ·
  <a href="#agents">Agents</a> ·
  <a href="#terminal">Terminal</a> ·
  <a href="#web-route-extraction">Web routes</a> ·
  <a href="#workspaces">Workspaces</a>
</p>

---

RustFlower is a Rust port of [Vineflower](https://github.com/Vineflower/vineflower). One executable provides a decompiler, an interactive shell and an MCP server. It includes the [Java class metadata](resources/runtime.vfr.NOTICE.md) needed for decompilation, so you can run it without installing a JVM.

- **Export a project.** Decompile a class, a JAR, a Spring Boot application or a WAR. Export a whole directory of JARs with a separate output tree for each archive.
- **Search before decompiling.** Index classes, strings, instructions and type relationships once per session. Open source for just the classes or methods you need.
- **Follow interface calls.** Compare exact bytecode references with possible targets through inheritance. Trace callers back to an entry point or find paths between two methods.
- **Extract web routes offline.** Match a request path to filters, a servlet, MVC interceptors and a controller. Inspect the registration site and distinguish conditional mappings from known ones.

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

## Quick start

To write source files to disk, replace `app.jar` with your input and choose a fresh output directory.

```sh
rustflower --folder app.jar out
```

To explore code without exporting it, start a named workspace from the repository root. This example uses the included [dispatch.jar](tests/data/search/dispatch.jar).

```sh
rustflower cli --workspace demo
```

At the `RustFlower [demo]>` prompt, run the following commands.

```text
add tests/data/search/dispatch.jar
method-refs dispatch.Base.label()
dispatch-refs dispatch.Base.label()
chain dispatch.Calls.entry dispatch.Base.label --polymorphic
method-source dispatch.Base.label
method-bytecode dispatch.Base.label
```

**Why does the same method have one exact match and four possible callers?** Only `viaBase` names `Base.label` in its bytecode. Calls through `Contract`, `Narrow` and `Inherited` can also reach that implementation. The chain query finds this two-call path in the [fixture](tests/data/search/DispatchFixture.java).

```text
Calls.entry → Calls.viaNarrow → Base.label
                               via Narrow.label at bytecode offset 1
```

The last hop depends on the receiver's runtime type. Use `method-bytecode dispatch.Calls.viaNarrow` to see the original interface call.

## Benchmarks

### Single-JAR decompilation

**Each process received exactly one JAR.** Across six inputs, a pre-release build of RustFlower ran **2.99–3.60× faster with one worker** and **6.61–13.22× faster with 24 workers** than Java Vineflower 1.12.0. Each figure is a median of three fresh processes on Windows 11 with a Core Ultra 9 275HX. Timing includes startup and writing files.

![Wall time and peak working set for each of six JARs with 24 workers](docs/benchmarks/single-jar.svg)

<details>
<summary>Show all timings, speedups and peak memory by JAR</summary>

Speedup is median Vineflower time divided by median RustFlower time. Peak memory covers the entire process, including the JVM for Vineflower.

**24 decompiler workers**

| Input | RustFlower | Vineflower | Speedup | RustFlower peak | Vineflower peak |
| --- | ---: | ---: | ---: | ---: | ---: |
| Commons Math 3.2 | 1.159 s | 7.659 s | **6.61×** | 160.4 MiB | 8,468.2 MiB |
| Guava 28.2-jre | 0.456 s | 4.400 s | **9.66×** | 116.8 MiB | 3,156.5 MiB |
| Jackson Databind 2.9.8 | 0.389 s | 3.522 s | **9.05×** | 86.5 MiB | 2,655.9 MiB |
| JD-GUI 1.6.6 | 0.776 s | 10.258 s | **13.22×** | 148.5 MiB | 5,977.7 MiB |
| Log4j Core 2.17.0 | 0.403 s | 3.880 s | **9.62×** | 84.9 MiB | 2,716.6 MiB |
| Lucene Core 7.7.0 | 0.873 s | 7.675 s | **8.79×** | 117.5 MiB | 6,096.4 MiB |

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

<details>
<summary>Indexing and search latency</summary>

Loading and indexing took **100.5 ms** for the six public JARs and **721.0 ms** for a separate local set of 241 JARs containing 77,079 class entries. The server used 24 indexing workers. Each search requested ten results over stdio. Repeated timings use 100 calls per query per run.

| Query | 6 JARs first | 6 JARs repeated | 241 JARs first | 241 JARs repeated |
| --- | ---: | ---: | ---: | ---: |
| Subtypes of `java.lang.Object` | 2.22 ms | 0.30 ms | 25.27 ms | 1.94 ms |
| Calls to `java.lang.String.length()` | 0.38 ms | 0.19 ms | 1.95 ms | 0.38 ms |
| Strings containing `java.lang` | 0.87 ms | 0.20 ms | 4.25 ms | 0.90 ms |

</details>

See the [measurement method and input hashes](docs/benchmarks/README.md), [72 single-JAR runs](docs/benchmarks/single-jar.csv) and [MCP samples](docs/benchmarks/mcp.csv).

## Agents

RustFlower exposes the same workspace through 22 MCP tools. Pick one transport.

### Stdio

Let the client launch the server. With `rustflower` on its `PATH`, use the command for [Codex](https://developers.openai.com/codex/mcp/) or [Claude Code](https://code.claude.com/docs/en/mcp).

```sh
# Codex
codex mcp add rustflower -- rustflower --mcp

# Claude Code
claude mcp add --transport stdio rustflower -- rustflower --mcp
```

For clients that use `mcpServers`, the equivalent configuration is shown below. Use the full executable path if the client cannot find `rustflower`.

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

### Streamable HTTP

```sh
rustflower --mcp http --host 127.0.0.1 --port 8765
```

Connect to `http://127.0.0.1:8765/mcp`. Clients connected to one server share the active workspace. Switching workspaces affects all of them.

### What to ask

> Open the sample JARs, find the controller for GET /books/42, list the interceptors in order and show me the method body. Tell me which registrations depend on an active profile.

Paths are local to the **server**. For the examples below, start it in the repository root or supply absolute paths. Both transports accept `--workspace NAME`. Without it, create a workspace or reopen one before running indexed queries.

| Question or action | Tool and arguments |
| --- | --- |
| Which workspace am I in? | `current_workspaces {}` |
| Show recent workspaces | `list_workspaces {"limit":5}` |
| Create a new workspace | `create_workspace {"name":"books"}` |
| Reopen an existing workspace | `switch_workspace {"name":"books"}` |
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
| Who can call an inherited implementation? | `search {"query":{"kind":"dispatch_references","symbol":"dispatch.Base.label()"}}` |
| Trace callers up to two hops away | `find_call_chains {"to":{"symbol":"dispatch.Base.label()"},"polymorphic":true,"max_depth":2}` |
| Unload one input by its ID | `remove_jar {"jar":0}` |

When a directory contains multiple applications, `match_url` groups results by application. Add `jar` to focus on one input.

For decompilation, check `isError` first. Read source directly from `structuredContent.source` and instructions from `structuredContent.instructions`. For duplicate classes, pass the `jar` and `entry` from the same search hit. Keep the `!/` separator in nested JAR paths. For paged searches, pass `next_offset` back as `scope.offset` with the same query and filters.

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

## Terminal

### Export source

```sh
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
| Find subclasses and implementations | `subtypes dispatch.Contract` |
| Include uses in signatures and annotations | `type-uses dispatch.Contract` |
| List outgoing calls | `calls-from dispatch.Calls.entry` |
| Trace all callers within two hops | `chain dispatch.Base.label --polymorphic --max-depth 2` |
| Show help for one command | `help chain` |

Method queries accept `java.lang.String.length` for every overload, `java.lang.String.length()` for the no-argument form and `java/lang/String.length()I` for the full JVM descriptor. Use `--jar` to select one input when class names collide.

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
