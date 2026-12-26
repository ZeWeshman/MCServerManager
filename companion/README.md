# MCManager Companion

The companion is maintained as **one codebase** and produces two distributable JARs:

| Artifact | Platforms | Purpose |
| --- | --- | --- |
| `mcmanager-companion-mod.jar` | Fabric 26.3, Forge 1.20.1, NeoForge 1.21.1 | Mod-loader integration |
| `mcmanager-companion-plugin.jar` | Bukkit-compatible servers (Spigot/Paper) and Velocity | Plugin integration |

The mod artifact currently targets these loader versions:

| Loader | Minecraft | Loader version |
| --- | --- | --- |
| Forge | 1.20.1 | 47.4.21 |
| NeoForge | 1.21.1 | 21.1.268 |
| Fabric | 26.3 | 0.20.1 |

The plugin artifact contains both Bukkit and Velocity entrypoints and their metadata. Each platform discovers only its own entrypoint. The Bukkit adapter compiles against the Spigot API 1.20.1 baseline and uses only Bukkit/Spigot API types at runtime, so it is intended to work on compatible Bukkit-based servers such as Spigot, Paper and Purpur. Velocity uses its native plugin API.

Both plugin adapters share the same loopback-only socket protocol and common runtime as the mod. They report online players and provide command suggestions; they do not report TPS/MSPT because those metrics are not meaningful for the proxy adapter and are not currently implemented for the Bukkit adapter. The mod continues to report tick metrics, players and command suggestions.

Build both artifacts from this directory with:

```sh
./gradlew clean companionJars
```

The resulting files are:

- `build/distributions/mcmanager-companion-mod.jar`
- `build/distributions/mcmanager-companion-plugin.jar`

You can also build them independently with `./gradlew modJar` and `./gradlew pluginJar`. `./gradlew universalJar` remains available for the combined mod-loader JAR under `build/universal/`.

All companion code targets Java 17 bytecode. The Fabric 26.3 server itself requires Java 25, but the companion's classes remain compatible with that runtime too. This is a deliberately pinned mod-loader compatibility matrix; plugin compatibility is based on the Bukkit 1.20.1 API baseline and Velocity 3.4 API. Add new targets only after building and testing against them.
