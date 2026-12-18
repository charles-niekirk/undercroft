import org.jetbrains.kotlin.gradle.dsl.JvmTarget
import org.openapitools.generator.gradle.plugin.tasks.GenerateTask

plugins {
    alias(libs.plugins.kotlin.multiplatform)
    alias(libs.plugins.kotlin.serialization)
    alias(libs.plugins.openapi.generator)
}

group = "undercroft"
version = "0.1.0"

// The generated client lives in the build directory, never in git. It is regenerated
// from ../../openapi.json whenever that file or this configuration changes.
val generatedDir = layout.buildDirectory.dir("generated/openapi")

val generateClient = tasks.register<GenerateTask>("generateClient") {
    generatorName.set("kotlin")
    library.set("multiplatform")
    inputSpec.set(rootProject.file("../../openapi.json").path)
    outputDir.set(generatedDir.get().asFile.path)
    packageName.set("undercroft.client")
    apiPackage.set("undercroft.client.api")
    modelPackage.set("undercroft.client.model")
    // Only the sources: our own build file, tests and docs replace the generator's.
    generateApiTests.set(false)
    generateModelTests.set(false)
    generateApiDocumentation.set(false)
    generateModelDocumentation.set(false)
    // One template is overridden: enums decode an unknown value to `UNRECOGNISED`.
    templateDir.set(layout.projectDirectory.dir("templates").asFile.path)
    // `details` and `geometry` on a card are free-form JSON.
    typeMappings.set(mapOf("AnyType" to "JsonElement"))
    importMappings.set(mapOf("JsonElement" to "kotlinx.serialization.json.JsonElement"))
    configOptions.set(
        mapOf(
            "dateLibrary" to "kotlinx-datetime",
            "enumPropertyNaming" to "UPPERCASE",
        ),
    )
}

kotlin {
    // Runs on any JDK 17+, and so on Android's JVM-compatible runtimes.
    jvm {
        compilerOptions.jvmTarget.set(JvmTarget.JVM_17)
    }

    // iOS devices and Apple-silicon simulators. No iosX64: Kotlin 2.5 dropped Intel Mac
    // hosts. Kotlin/Native builds these only on a Mac with Xcode; elsewhere Gradle skips them.
    iosArm64()
    iosSimulatorArm64()

    sourceSets {
        commonMain {
            kotlin.srcDir(generatedDir.map { it.dir("src/commonMain/kotlin") })
            dependencies {
                api(libs.ktor.client.core)
                api(libs.ktor.client.content.negotiation)
                api(libs.ktor.serialization.kotlinx.json)
                api(libs.kotlinx.serialization.json)
                api(libs.kotlinx.coroutines.core)
                api(libs.kotlinx.datetime)
            }
        }
        commonTest.dependencies {
            implementation(kotlin("test"))
            implementation(libs.ktor.client.mock)
            implementation(libs.kotlinx.coroutines.test)
        }
        jvmMain.dependencies {
            implementation(libs.ktor.client.okhttp)
        }
        // The default source set of iosArm64 and iosSimulatorArm64, through the hierarchy template.
        iosMain.dependencies {
            implementation(libs.ktor.client.darwin)
        }
    }
}

tasks.withType<org.jetbrains.kotlin.gradle.tasks.KotlinCompilationTask<*>>().configureEach {
    dependsOn(generateClient)
}
