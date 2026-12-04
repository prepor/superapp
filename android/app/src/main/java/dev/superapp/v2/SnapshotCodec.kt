/**
 * Pure JVM-safe JSON codec for `AppSnapshot` and `CoreCommand` (zero Android SDK or
 * `System.loadLibrary` dependency so JUnit contract tests run strictly against Rust goldens).
 */
package dev.superapp.v2

import kotlinx.serialization.builtins.MapSerializer
import kotlinx.serialization.builtins.serializer
import kotlinx.serialization.json.Json
import kotlinx.serialization.json.JsonElement

internal object SnapshotCodec {
    /** Production decoder: tolerates forward-compatible fields safely on device. */
    val lenientJson = Json {
        ignoreUnknownKeys = true
        encodeDefaults = true
        classDiscriminator = "type"
    }

    /** Strict test decoder: fails immediately if Rust adds/renames any DTO field Kotlin missed. */
    val strictJson = Json {
        ignoreUnknownKeys = false
        encodeDefaults = true
        classDiscriminator = "type"
    }

    fun decodeSnapshot(raw: String): AppSnapshot =
        lenientJson.decodeFromString(AppSnapshot.serializer(), raw)

    fun decodeSnapshotStrict(raw: String): AppSnapshot =
        strictJson.decodeFromString(AppSnapshot.serializer(), raw)

    fun decodeGoldenSuiteStrict(raw: String): Map<String, AppSnapshot> =
        strictJson.decodeFromString(
            MapSerializer(String.serializer(), AppSnapshot.serializer()),
            raw,
        )

    fun encodeGoldenSuiteStrict(suite: Map<String, AppSnapshot>): JsonElement =
        strictJson.encodeToJsonElement(
            MapSerializer(String.serializer(), AppSnapshot.serializer()),
            suite,
        )

    fun parseJsonElement(raw: String): JsonElement = strictJson.parseToJsonElement(raw)

    fun encodeCommand(command: CoreCommand): String =
        lenientJson.encodeToString(CoreCommand.serializer(), command)
}
