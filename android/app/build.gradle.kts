import com.android.build.api.artifact.SingleArtifact
import org.w3c.dom.Element
import javax.xml.parsers.DocumentBuilderFactory
import java.util.Properties

plugins {
    alias(libs.plugins.android.application)
    alias(libs.plugins.kotlin.compose)
    alias(libs.plugins.kotlin.serialization)
}

// The release key stays outside git; see README.md "Release signing".
val keystoreFile = rootProject.file("keystore.properties")

android {
    namespace = "local.asb.companion"
    compileSdk {
        version = release(37) { minorApiLevel = 1 }
    }
    buildToolsVersion = "37.0.0"

    defaultConfig {
        applicationId = "io.github.jamir_boop.asb"
        minSdk = 29
        targetSdk = 36
        versionCode = 1
        versionName = "0.1.0"
    }

    val releaseSigning = if (keystoreFile.exists()) {
        val keystore = Properties().apply { keystoreFile.inputStream().use(::load) }
        signingConfigs.create("release") {
            storeFile = rootProject.file(keystore.getProperty("storeFile"))
            storePassword = keystore.getProperty("storePassword")
            keyAlias = keystore.getProperty("keyAlias")
            keyPassword = keystore.getProperty("keyPassword")
        }
    } else {
        // Without keystore.properties, the local debug key signs the release build.
        signingConfigs.getByName("debug")
    }

    buildTypes {
        release {
            isMinifyEnabled = true
            proguardFiles(getDefaultProguardFile("proguard-android-optimize.txt"), "proguard-rules.pro")
            // Keep this one-token form: fdroidserver deletes this line and builds an unsigned APK.
            signingConfig = releaseSigning
        }
    }

    // The dependency block is encrypted for Google Play only; F-Droid rejects an APK that has it.
    dependenciesInfo {
        includeInApk = false
        includeInBundle = false
    }

    compileOptions {
        sourceCompatibility = JavaVersion.VERSION_17
        targetCompatibility = JavaVersion.VERSION_17
    }

    buildFeatures {
        compose = true
    }

    testOptions {
        // Robolectric reads the app resources (strings, themes) of the chat screen.
        unitTests.isIncludeAndroidResources = true
        unitTests.all {
            // Robolectric reaches OpenJDK internals; it needs these on JDK 17 and later (robolectric.org/getting-started).
            it.jvmArgs(
                "--add-opens=java.base/java.lang=ALL-UNNAMED",
                "--add-opens=java.base/java.util=ALL-UNNAMED",
                "--add-opens=java.base/java.io=ALL-UNNAMED",
                "--add-opens=java.base/java.net=ALL-UNNAMED",
                "--add-opens=java.base/java.security=ALL-UNNAMED",
                "--add-opens=java.base/java.text=ALL-UNNAMED",
                "--add-opens=java.base/jdk.internal.access=ALL-UNNAMED",
                "--add-opens=java.desktop/java.awt.font=ALL-UNNAMED",
                "--add-opens=jdk.compiler/com.sun.tools.javac.api=ALL-UNNAMED",
            )
        }
    }
}

kotlin {
    compilerOptions {
        jvmTarget.set(org.jetbrains.kotlin.gradle.dsl.JvmTarget.JVM_17)
    }
}

dependencies {
    implementation(platform(libs.compose.bom))
    implementation(libs.activity.compose)
    implementation(libs.compose.material3)
    implementation(libs.compose.ui)
    implementation(libs.compose.material.icons)
    implementation(libs.lifecycle.runtime.compose)
    implementation(libs.lifecycle.viewmodel.compose)
    implementation(libs.work.runtime)
    implementation(libs.okhttp)
    implementation(libs.serialization.json)
    implementation(libs.coroutines.android)
    implementation(libs.camera.camera2)
    implementation(libs.camera.lifecycle)
    implementation(libs.camera.view)
    implementation(libs.zxing.core)
    testImplementation(libs.junit)
    testImplementation(libs.okhttp.mockwebserver)
    testImplementation(libs.okhttp.tls)
    testImplementation(libs.coroutines.test)
    testImplementation(libs.robolectric)
    testImplementation(libs.compose.ui.test.junit4)
    // ui-test-manifest gives the test an Activity host for its Compose content; test scope only.
    debugImplementation(libs.compose.ui.test.manifest)
}

abstract class CopyPetAssets : DefaultTask() {
    @get:InputFile abstract val sprites: RegularFileProperty
    @get:OutputDirectory abstract val outputDirectory: DirectoryProperty

    @TaskAction fun copySprites() {
        sprites.get().asFile.copyTo(outputDirectory.file("pets/pets.json").get().asFile, overwrite = true)
    }
}

androidComponents.onVariants { variant ->
    val copyPets = tasks.register<CopyPetAssets>("copy${variant.name.replaceFirstChar(Char::uppercase)}PetAssets") {
        sprites.set(rootProject.file("../assets/pets/pets.json"))
    }
    variant.sources.assets!!.addGeneratedSourceDirectory(copyPets, CopyPetAssets::outputDirectory)
}

androidComponents.onVariants(androidComponents.selector().withBuildType("release")) { variant ->
    val manifest = variant.artifacts.get(SingleArtifact.MERGED_MANIFEST)
    val seeds = layout.buildDirectory.file("outputs/mapping/release/seeds.txt")
    val marker = layout.buildDirectory.file("verification/release-constructors.txt")
    val verifyReleaseConstructors = tasks.register("verifyReleaseConstructors") {
        dependsOn("minifyReleaseWithR8")
        inputs.files(manifest, seeds).withPathSensitivity(PathSensitivity.NAME_ONLY)
        outputs.file(marker)
        outputs.cacheIf { true }
        doLast {
            val kept = seeds.get().asFile.readLines().toSet()
            // Only Room database classes have a kept class line ending in _Impl.
            val required = kept.filterTo(sortedSetOf()) { ':' !in it && it.endsWith("_Impl") }
            val root = DocumentBuilderFactory.newInstance().newDocumentBuilder()
                .parse(manifest.get().asFile).documentElement
            val packageName = root.getAttribute("package")
            val elements = root.getElementsByTagName("*")
            for (index in 0 until elements.length) {
                val element = elements.item(index) as Element
                when (element.tagName) {
                    "application", "activity", "service", "receiver", "provider" -> Unit
                    "meta-data" -> if (element.getAttribute("android:value") != "androidx.startup") continue
                    else -> continue
                }
                val name = element.getAttribute("android:name")
                if (name.isNotEmpty()) required.add(if (name.startsWith('.')) packageName + name else name)
            }
            val missing = required.filter { "$it: ${it.substringAfterLast('.')}()" !in kept }
            if (missing.isNotEmpty()) {
                throw GradleException(missing.joinToString("\n") { "Missing constructor: $it.<init>()" })
            }
            marker.get().asFile.writeText(required.joinToString("\n", postfix = "\n"))
        }
    }
    tasks.matching { it.name == "assembleRelease" }.configureEach { dependsOn(verifyReleaseConstructors) }
}
