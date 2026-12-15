package ferron;

import java.util.concurrent.atomic.AtomicBoolean;
import java.util.regex.Pattern;
import org.junit.jupiter.api.extension.AfterAllCallback;
import org.junit.jupiter.api.extension.ConditionEvaluationResult;
import org.junit.jupiter.api.extension.ExecutionCondition;
import org.junit.jupiter.api.extension.ExtensionContext;

public final class FerronInvocation implements ExecutionCondition, AfterAllCallback {
    private static final Pattern INVOCATION = Pattern.compile("/\\[test-template-invocation:#(\\d+)\\]$");
    private final String owner = System.getProperty("ferron.junit.owner");
    private final String index = System.getProperty("ferron.junit.invocation");
    private final AtomicBoolean found = new AtomicBoolean();

    @Override
    public ConditionEvaluationResult evaluateExecutionCondition(ExtensionContext context) {
        // Gradle may include descendants when filtering a method on a containing class.
        if (owner != null && context.getTestClass().isPresent()) {
            String current = context.getRequiredTestClass().getName();
            boolean ancestor = context.getTestMethod().isEmpty() && owner.startsWith(current + "$");
            if (!owner.equals(current) && !ancestor) {
                return ConditionEvaluationResult.disabled("Selected class " + owner);
            }
        }
        if (index == null || context.getTestMethod().isEmpty()) {
            return ConditionEvaluationResult.enabled("No invocation filter");
        }
        var id = context.getUniqueId();
        var match = INVOCATION.matcher(id);
        if (match.find()) {
            if (index.equals(match.group(1))) {
                found.set(true);
                return ConditionEvaluationResult.enabled("Selected invocation");
            }
            return ConditionEvaluationResult.disabled("Selected invocation " + index);
        }
        if (id.contains("/[test-template:")) {
            return ConditionEvaluationResult.enabled("Discover invocations");
        }
        return ConditionEvaluationResult.disabled("Expected a test template");
    }

    @Override
    public void afterAll(ExtensionContext context) {
        if (index != null && context.getParent().flatMap(ExtensionContext::getTestClass).isEmpty()
                && !found.get()) {
            throw new IllegalArgumentException("No JUnit invocation #" + index);
        }
    }
}
