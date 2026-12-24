# How the RustFlower benchmarks were measured

[Results in the README](../../README.md#benchmarks) · [Single-JAR runs](single-jar.csv) · [MCP samples](mcp.csv)

These measurements used a development build made before RustFlower 1.0.0. Its version banner still followed Vineflower's numbering and read `1.12.0`. The executable hash below identifies the measured build.

The test machine ran Windows 11 x64 (build 26300) on an Intel Core Ultra 9 275HX with 24 logical CPUs. Timed jobs ran one at a time. Windows could reuse cached input files between runs. Machine load, storage, JVM settings and the contents of a JAR can all change the results.

## Inputs

The six public JARs contain 8,265 class entries in 13.30 MiB of archives. The links identify the exact inputs. Keep them in a directory of their own so a recursive batch does not pick up the decompiler JAR.

| Input | Class entries | SHA-256 |
| --- | ---: | --- |
| [commons-math3-3.2.jar](https://repo.maven.apache.org/maven2/org/apache/commons/commons-math3/3.2/commons-math3-3.2.jar) | 1,001 | `6268a9a0ea3e769fc493a21446664c0ef668e48c93d126791f6f3f757978fee2` |
| [guava-28.2-jre.jar](https://repo.maven.apache.org/maven2/com/google/guava/guava/28.2-jre/guava-28.2-jre.jar) | 1,968 | `fc3aa363ad87223d1fbea584eee015a862150f6d34c71f24dc74088a635f08ef` |
| [jackson-databind-2.9.8.jar](https://repo.maven.apache.org/maven2/com/fasterxml/jackson/core/jackson-databind/2.9.8/jackson-databind-2.9.8.jar) | 624 | `2351c3eba73a545db9079f5d6d768347ad72666537362c8220fe3e950a55a864` |
| [jd-gui-1.6.6.jar](https://github.com/java-decompiler/jd-gui/releases/tag/v1.6.6) | 1,607 | `2c9d3efa8b06438a7284139f68f6efcbfb2a11e0b9d20a3370d50189685afc0b` |
| [log4j-core-2.17.0.jar](https://repo.maven.apache.org/maven2/org/apache/logging/log4j/log4j-core/2.17.0/log4j-core-2.17.0.jar) | 1,127 | `65c33dc9b24a5e5f6cacae62680641582894749c7bf16c951032ef92f3e12a60` |
| [lucene-core-7.7.0.jar](https://repo.maven.apache.org/maven2/org/apache/lucene/lucene-core/7.7.0/lucene-core-7.7.0.jar) | 1,938 | `a919e962f259e9fed8d1ec21088e246f7d391961007f6624f2b6e3737af968a2` |

A second, local collection contains 241 distinct JARs, 77,079 class entries and 137.41 MiB of archives. The collection is private. Its aggregate measurements illustrate a larger workload. Use the six public inputs for reproducible comparisons.

## One JAR per process

The Rust build used the [pinned toolchain](../../rust-toolchain.toml) and release profile, with debug information stripped. The Java baseline was the [Vineflower 1.12.0 release](https://github.com/Vineflower/vineflower/releases/tag/1.12.0) from [Maven Central](https://repo.maven.apache.org/maven2/org/vineflower/vineflower/1.12.0/vineflower-1.12.0.jar) on Java HotSpot 24.0.1+9 with default heap, JIT and GC settings. RustFlower's [embedded runtime metadata](../../resources/runtime.vfr.NOTICE.md) also comes from JDK 24.0.1.

| Executable | SHA-256 of measured file |
| --- | --- |
| `rustflower.exe` | `af53179977b42dd63a4d726e19117eee7cda4a545342e7b757fe00a73f5e7e5f` |
| `vineflower-1.12.0.jar` | `1dfcfe974395734fa467ce620661c7623d05ba83670de0529b1fbd63ff548b9d` |

For each input, run each command with `--thread-count=1` and `--thread-count=24`. Use a new empty output directory and a new process every time. The thread count controls decompiler workers. JVM compilation, GC, I/O and other helper threads may still run.

```sh
rustflower --thread-count=24 --log-level=error --folder inputs/guava-28.2-jre.jar out-rust
java -jar vineflower-1.12.0.jar --thread-count=24 --log-level=error --folder inputs/guava-28.2-jre.jar out-java
```

- Repeat each pairing three times, alternating engine order. Each measurement uses one input, one engine and one worker setting. The comparison covers 72 separate processes. No warm JVM is shared.
- Measure wall time from just before starting the process through process exit, including startup, runtime loading and output writes. Read user plus kernel CPU time and the Windows [peak working set](https://learn.microsoft.com/en-us/windows/win32/api/psapi/ns-psapi-process_memory_counters) from the process handle. This includes the whole runtime, including the JVM when present.
- Compute time and peak medians independently. Speedup is median Vineflower wall time divided by median RustFlower wall time, calculated before rounding.
- After timing, count the `.java` files, count occurrences of `Couldn't be decompiled`, and hash the sorted relative paths and file contents. The paths hash uses UTF-8 paths with forward slashes, each followed by LF. The source tree hash uses each path followed by a NUL byte and the binary SHA-256 of the file contents. An inner class can share a source file with its enclosing class. Matching file counts alone do not establish semantic equivalence.

## Output checks

Both engines produced the same set of Java paths for each input. The six inputs yielded 4,231 Java files in total. For each input, RustFlower produced the same source tree hash in every run, including across worker counts. No failure marker appeared in the RustFlower output. Each Vineflower run on Lucene contained one failure marker. The other five inputs had none. These checks do not compare source text between engines or test whether generated code recompiles.

## MCP measurements

Each run starts a fresh RustFlower stdio server, sends `initialize` and `notifications/initialized`, then issues one request at a time. The client runs in a separate process. Timings begin before serializing a request and end after parsing the reply, so they include local transport and JSON handling. Server startup is excluded. There are three runs of each scenario.

### Export a directory

Call `decompile_jars` without selecting a search workspace. Use the six public inputs and a fresh output root for each request.

```json
{"input":"inputs","output_dir":"out/batch-1","skip_public_libraries":false}
```

The server processes one archive at a time, allowing independent groups of classes within each archive to run in parallel. The host exposes 24 logical CPUs. Each JAR gets its own output tree and decompiler context. The export does not reuse an index from `add_jar`. No public-library lookup or skipping is enabled.

Make three consecutive calls in the same server, changing the output root for each call. Report the median for each call position across three servers. Throughput is input class entries divided by median wall time. Peak memory is cumulative since that server started. The current working set is sampled at the reply. All three outputs of the first server were checked and had the same Java source tree hash. These numbers answer different questions when an allocator retains memory between requests.

For the separate 241-JAR collection, make one export request per fresh server and take the median of three runs. The reported outcomes come from the server response. Each destination was temporary. Only the aggregate counts and measurements were retained.

Passing multiple top-level archives to a single CLI command has different semantics. RustFlower keeps class state across input units and skips its [per-unit parallel batch plan](../../src/fernflower/fernflower.rs) in that case. The CLI timing comparisons use one JAR per invocation.

### Index and search

Start a separate process per collection and run this sequence. Each search returns up to ten locations while computing the full hit count.

| Stage | Request |
| --- | --- |
| Empty | `create_workspace {"name":"bench"}` in a clean profile |
| Loaded | `add_jar {"path":"inputs","jobs":24}` |
| Subtypes | `search {"query":{"kind":"subtypes","owner":"java.lang.Object"},"scope":{"limit":10}}` |
| Method references | `search {"query":{"kind":"method_references","symbol":"java.lang.String.length()"},"scope":{"limit":10}}` |
| String constants | `search {"query":{"kind":"strings","value":"java.lang"},"scope":{"limit":10}}` |
| Switched | Check `list_jars {}`, then `create_workspace {"name":"empty"}` |

For each query, time the first request, then repeat it 100 times and check that the replies match. The hot figure is the median of the three within-run medians. The first subtype request can initialize hierarchy data. Later requests use the same populated workspace. No other query family is run between the first and repeated calls for one query.

### Reading the measurements

The [MCP samples](mcp.csv) record the server's current working set (resident pages), process peak working set and [unique set size](https://psutil.readthedocs.io/stable/#psutil.Process.memory_full_info) (private resident pages) in MiB. Working set includes resident memory-mapped pages. USS is part of that total. Neither is the size of the index on disk.

We read Windows process counters with `GetProcessMemoryInfo` and USS with psutil 7.2.2. Memory was sampled after a response and before the next operation, without forcing a working-set trim. A later idle reading can change as Windows reclaims pages. The readings exclude the MCP client. The six-JAR measurements use the published inputs above. The 241-JAR rows use aggregate counts only.
