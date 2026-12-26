# MCManager Companion

The companion is built as **one universal JAR** for the Minecraft installations currently used with MCServerManager:

| Loader | Minecraft | Loader version |
| --- | --- | --- |
| Forge | 1.20.1 | 47.4.21 |
| NeoForge | 1.21.1 | 21.1.268 |
| Fabric | 26.3 | 0.20.1 |

Build it from this directory with:

```sh
./gradlew clean universalJar
```

The resulting artifact is `build/universal/mcmanager-companion.jar`. It contains all three loader entrypoints and their loader-specific metadata. Each loader discovers only its own entrypoint; the shared protocol, socket server and tick measurement code do not link against Minecraft classes.

The loader adapters are compiled against their respective Minecraft/loader APIs. The shared runtime targets Java 17, while the Fabric 26.3 server itself requires Java 25. The final JAR intentionally keeps each adapter's bytecode at Java 17 so a loader can inspect the archive without encountering classes compiled for a newer Java runtime.

This is a deliberately pinned compatibility matrix, not a claim that every intermediate Minecraft version or every Forge-family fork is supported. Add a target only after its adapter and the assembled JAR have been built and tested against that loader version.
