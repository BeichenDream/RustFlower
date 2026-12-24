# runtime.vfr

The Java runtime built into the decompiler (see `src/util/runtime_pack.rs`): what the decompiler
reads of the classes of a JDK, so that no JDK is needed to decompile.

- Made from: OpenJDK 24.0.1 (build 24.0.1+9-30), the `jmods` of the build published at
  jdk.java.net, all 70 modules (27,076 classes).
- Made with: `cargo run --release --bin pack_runtime -- <java home> resources/runtime.vfr`
  (every class is checked: read as a library class, the reduced class has the structure of the
  class in its module).
- Contents: the class files without the code of their methods and without the attributes the
  decompiler does not read of library classes; constant pool entries only the dropped parts
  referred to are emptied.
- The class data blocks are stored as raw DEFLATE streams produced by Zopfli.

OpenJDK is licensed under the GNU General Public License, version 2, with the Classpath
Exception (see the `legal` directory of the JDK, `java.base/LICENSE` and
`java.base/ASSEMBLY_EXCEPTION`).
