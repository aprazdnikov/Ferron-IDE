#!/bin/sh
set -eu

case "${JUNIT_MAJOR:-5}" in
    5)
        junit_package=org.junit.jupiter.api
        assertions=Assertions
        junit_dependencies="testImplementation 'org.junit.jupiter:junit-jupiter:5.13.4'
    testRuntimeOnly 'org.junit.platform:junit-platform-launcher:1.13.4'"
        test_framework='test { useJUnitPlatform() }'
        ;;
    4)
        junit_package=org.junit
        assertions=Assert
        junit_dependencies="testImplementation 'junit:junit:4.13.2'"
        test_framework=''
        ;;
    *)
        echo "JUNIT_MAJOR must be 4 or 5" >&2
        exit 2
        ;;
esac

profile=$(CDPATH= cd "$(dirname "$0")/../profiles/kotlin" && pwd)
project=$(mktemp -d "${TMPDIR:-/tmp}/ferron-kotlin.XXXXXXXX")
cd "$project"
mkdir -p .zed pricing/src/main/kotlin/pricing app/src/main/kotlin/app app/src/test/kotlin/app
cp "$profile/ferron-junit.gradle" "$profile/../ferron-junit.py" "$profile/debug.json" "$profile/settings.json" "$profile/tasks.json" .zed/
cat >settings.gradle <<'GRADLE'
pluginManagement {
    repositories { mavenCentral() }
}
rootProject.name = 'ferron-kotlin'
include 'pricing', 'app'
GRADLE
cat >build.gradle <<'GRADLE'
plugins {
    id 'org.jetbrains.kotlin.jvm' version '2.3.20' apply false
}
subprojects {
    apply plugin: 'org.jetbrains.kotlin.jvm'
    repositories { mavenCentral() }
}
GRADLE
cat >app/build.gradle <<GRADLE
apply plugin: 'application'
application { mainClass = 'app.MainKt' }
dependencies {
    implementation project(':pricing')
    $junit_dependencies
}
$test_framework
GRADLE
cat >pricing/src/main/kotlin/pricing/Price.kt <<'KT'
package pricing

fun total(price: Int, count: Int): Int = price * count
KT
cat >app/src/main/kotlin/app/Main.kt <<'KT'
package app

import pricing.total

fun main() {
    println(total(7, 6))
}
KT
cat >app/src/test/kotlin/app/PriceTest.kt <<KT
package app

import $junit_package.$assertions.assertEquals
import $junit_package.Test
import pricing.total

class PriceTest {
    @Test
    fun calculatesTotal() {
        assertEquals(42, total(7, 6))
    }

    @Test
    fun zeroQuantity() {
        assertEquals(0, total(7, 0))
    }
}
KT
if [ "${JUNIT_MAJOR:-5}" = 5 ]; then
    mkdir -p app/src/test/java/ferron app/src/test/resources/META-INF/services
    cp "$profile/../FerronInvocation.java" app/src/test/java/ferron/
    echo ferron.FerronInvocation >app/src/test/resources/META-INF/services/org.junit.jupiter.api.extension.Extension
    cat >app/src/test/kotlin/app/QuantityTest.kt <<'TEST'
package app

import org.junit.jupiter.api.Nested
import org.junit.jupiter.api.Test
import org.junit.jupiter.params.ParameterizedTest
import org.junit.jupiter.params.provider.CsvSource
import pricing.total
import org.junit.jupiter.api.Assertions.assertEquals

class QuantityTest {
    @ParameterizedTest
    @CsvSource("2, 14", "3, 21")
    fun regular(count: Int, expected: Int) {
        assertEquals(expected, total(7, count))
    }

    @Nested
    inner class Bulk {
        @Test
        fun empty() {
            assertEquals(0, total(7, 0))
        }

        @ParameterizedTest
        @CsvSource("6, 42", "8, 56")
        fun volume(count: Int, expected: Int) {
            assertEquals(expected, total(7, count))
        }
    }
}
TEST
    cat >app/src/test/kotlin/app/SourceTest.kt <<'TEST'
package app

import org.junit.jupiter.api.Nested
import org.junit.jupiter.api.TestInstance
import org.junit.jupiter.params.ParameterizedTest
import org.junit.jupiter.params.provider.Arguments
import org.junit.jupiter.params.provider.MethodSource
import pricing.total
import org.junit.jupiter.api.Assertions.assertEquals

class SourceTest {
    @Nested
    inner class Packs {
        @Nested
        @TestInstance(TestInstance.Lifecycle.PER_CLASS)
        inner class Boxes {
            @ParameterizedTest
            @MethodSource("samples")
            fun cost(count: Int, expected: Int) {
                assertEquals(expected, total(7, count))
            }

            fun samples() = listOf(Arguments.of(4, 28), Arguments.of(5, 35))

            @Nested
            inner class Large {
                @ParameterizedTest
                @MethodSource("app.SourceTest#larger")
                fun cost(count: Int, expected: Int) {
                    assertEquals(expected, total(7, count))
                }
            }
        }
    }

    companion object {
        @JvmStatic
        fun larger() = listOf(Arguments.of(10, 70), Arguments.of(12, 84), Arguments.of(15, 105))
    }
}
TEST
fi
gradle wrapper --no-validate-url \
    --gradle-distribution-url "${FERRON_GRADLE_URL:-https://services.gradle.org/distributions/gradle-9.2.1-bin.zip}" \
    --gradle-distribution-sha256-sum 72f44c9f8ebcb1af43838f45ee5c4aa9c5444898b3468ab3f4af7b6076c5bc3f
./gradlew :app:test
result=$(./gradlew -q :app:run)
test "$result" = 42
printf '%s\n' "$project"
