#!/bin/sh
set -eu

case "${JUNIT_MAJOR:-5}" in
    5)
        junit_package=org.junit.jupiter.api
        assertions=Assertions
        junit_group=org.junit.jupiter
        junit_artifact=junit-jupiter
        junit_version=5.13.4
        ;;
    4)
        junit_package=org.junit
        assertions=Assert
        junit_group=junit
        junit_artifact=junit
        junit_version=4.13.2
        ;;
    *)
        echo "JUNIT_MAJOR must be 4 or 5" >&2
        exit 2
        ;;
esac

profile=$(CDPATH= cd "$(dirname "$0")/../profiles/java" && pwd)
project=$(mktemp -d "${TMPDIR:-/tmp}/ferron-java.XXXXXXXX")
cd "$project"
mkdir -p .zed pricing/src/main/java/pricing app/src/main/java/app app/src/test/java/app
cp "$profile/../ferron-junit.py" "$profile/debug.json" "$profile/settings.json" "$profile/tasks.json" .zed/
cat >pom.xml <<'XML'
<project xmlns="http://maven.apache.org/POM/4.0.0">
  <modelVersion>4.0.0</modelVersion>
  <groupId>example.ferron</groupId>
  <artifactId>parent</artifactId>
  <version>1.0</version>
  <packaging>pom</packaging>
  <modules><module>pricing</module><module>app</module></modules>
  <properties>
    <maven.compiler.release>21</maven.compiler.release>
    <project.build.sourceEncoding>UTF-8</project.build.sourceEncoding>
  </properties>
  <build><plugins>
    <plugin><artifactId>maven-resources-plugin</artifactId><version>3.3.1</version></plugin>
    <plugin><artifactId>maven-jar-plugin</artifactId><version>3.1.2</version></plugin>
    <plugin><artifactId>maven-compiler-plugin</artifactId><version>3.14.0</version></plugin>
    <plugin><artifactId>maven-surefire-plugin</artifactId><version>3.5.4</version></plugin>
  </plugins></build>
</project>
XML
for module in pricing app; do
    cat >"$module/pom.xml" <<XML
<project xmlns="http://maven.apache.org/POM/4.0.0">
  <modelVersion>4.0.0</modelVersion>
  <parent>
    <groupId>example.ferron</groupId>
    <artifactId>parent</artifactId>
    <version>1.0</version>
  </parent>
  <artifactId>$module</artifactId>
XML
done
cat >>pricing/pom.xml <<'XML'
  <properties>
    <surefire.failIfNoSpecifiedTests>false</surefire.failIfNoSpecifiedTests>
  </properties>
</project>
XML
cat >>app/pom.xml <<XML
  <properties>
    <failIfNoTests>true</failIfNoTests>
  </properties>
  <dependencies>
    <dependency>
      <groupId>example.ferron</groupId>
      <artifactId>pricing</artifactId>
      <version>\${project.version}</version>
    </dependency>
    <dependency>
      <groupId>$junit_group</groupId>
      <artifactId>$junit_artifact</artifactId>
      <version>$junit_version</version>
      <scope>test</scope>
    </dependency>
  </dependencies>
</project>
XML
cat >pricing/src/main/java/pricing/Price.java <<'JAVA'
package pricing;

public class Price {
    public static int total(int price, int count) {
        return price * count;
    }
}
JAVA
cat >app/src/main/java/app/Main.java <<'JAVA'
package app;

import pricing.Price;

public class Main {
    public static void main(String[] args) {
        System.out.println(Price.total(7, 6));
    }
}
JAVA
cat >app/src/test/java/app/PriceTest.java <<JAVA
package app;

import $junit_package.Test;
import pricing.Price;
import static $junit_package.$assertions.assertEquals;

public class PriceTest {
    @Test
    public void calculatesTotal() {
        assertEquals(42, Price.total(7, 6));
    }

    @Test
    public void zeroQuantity() {
        assertEquals(0, Price.total(7, 0));
    }
}
JAVA
if [ "${JUNIT_MAJOR:-5}" = 5 ]; then
    mkdir -p app/src/test/java/ferron app/src/test/resources/META-INF/services
    cp "$profile/../FerronInvocation.java" app/src/test/java/ferron/
    echo ferron.FerronInvocation >app/src/test/resources/META-INF/services/org.junit.jupiter.api.extension.Extension
    cat >app/src/test/java/app/QuantityTest.java <<'TEST'
package app;

import org.junit.jupiter.api.Nested;
import org.junit.jupiter.api.Test;
import org.junit.jupiter.params.ParameterizedTest;
import org.junit.jupiter.params.provider.CsvSource;
import pricing.Price;
import static org.junit.jupiter.api.Assertions.assertEquals;

class QuantityTest {
    @ParameterizedTest
    @CsvSource({"2, 14", "3, 21"})
    void regular(int count, int expected) {
        assertEquals(expected, Price.total(7, count));
    }

    @Nested
    class Bulk {
        @Test
        void empty() {
            assertEquals(0, Price.total(7, 0));
        }

        @ParameterizedTest
        @CsvSource({"6, 42", "8, 56"})
        void volume(int count, int expected) {
            assertEquals(expected, Price.total(7, count));
        }
    }
}
TEST
    cat >app/src/test/java/app/SourceTest.java <<'TEST'
package app;

import org.junit.jupiter.api.Nested;
import org.junit.jupiter.api.TestInstance;
import org.junit.jupiter.params.ParameterizedTest;
import org.junit.jupiter.params.provider.Arguments;
import org.junit.jupiter.params.provider.MethodSource;
import pricing.Price;
import static org.junit.jupiter.api.Assertions.assertEquals;

class SourceTest {
    @Nested
    class Packs {
        @Nested
        @TestInstance(TestInstance.Lifecycle.PER_CLASS)
        class Boxes {
            @ParameterizedTest
            @MethodSource("samples")
            void cost(int count, int expected) {
                assertEquals(expected, Price.total(7, count));
            }

            Arguments[] samples() {
                return new Arguments[]{Arguments.of(4, 28), Arguments.of(5, 35)};
            }

            @Nested
            class Large {
                @ParameterizedTest
                @MethodSource("app.SourceTest#larger")
                void cost(int count, int expected) {
                    assertEquals(expected, Price.total(7, count));
                }
            }
        }
    }

    static Arguments[] larger() {
        return new Arguments[]{Arguments.of(10, 70), Arguments.of(12, 84), Arguments.of(15, 105)};
    }
}
TEST
fi
mvn -B -ntp package
result=$(java -cp app/target/classes:pricing/target/classes app.Main)
test "$result" = 42
printf '%s\n' "$project"
