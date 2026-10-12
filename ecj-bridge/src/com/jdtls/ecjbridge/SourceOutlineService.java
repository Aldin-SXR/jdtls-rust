package com.jdtls.ecjbridge;

import java.util.ArrayDeque;
import java.util.ArrayList;
import java.util.Arrays;
import java.util.Deque;
import java.util.LinkedHashMap;
import java.util.List;
import java.util.Map;
import org.eclipse.jdt.internal.compiler.ISourceElementRequestor;
import org.eclipse.jdt.internal.compiler.SourceElementParser;
import org.eclipse.jdt.internal.compiler.SourceElementRequestorAdapter;
import org.eclipse.jdt.internal.compiler.batch.CompilationUnit;
import org.eclipse.jdt.internal.compiler.impl.CompilerOptions;
import org.eclipse.jdt.internal.compiler.problem.DefaultProblemFactory;

/** Compiler declaration facts from the parser used by JDT's SourceMapper. */
final class SourceOutlineService extends SourceElementRequestorAdapter {
    private final List<Map<String, Object>> types = new ArrayList<>();
    private final Deque<Integer> stack = new ArrayDeque<>();
    private final int[] lines;
    private final boolean includeMethods;
    private final Deque<Map<String, Object>> methods = new ArrayDeque<>();

    private SourceOutlineService(String source, boolean includeMethods) {
        this.includeMethods = includeMethods;
        List<Integer> starts = new ArrayList<>();
        starts.add(0);
        for (int i = 0; i < source.length(); i++) {
            if (source.charAt(i) == '\r') {
                if (i + 1 < source.length() && source.charAt(i + 1) == '\n') i++;
                starts.add(i + 1);
            } else if (source.charAt(i) == '\n') starts.add(i + 1);
        }
        lines = starts.stream().mapToInt(Integer::intValue).toArray();
    }

    private SemanticIndexService.Rng range(int start, int end) {
        var range = new SemanticIndexService.Rng();
        int line = Arrays.binarySearch(lines, Math.max(0, start));
        if (line < 0) line = -line - 2;
        range.sl = line; range.sc = Math.max(0, start) - lines[line];
        line = Arrays.binarySearch(lines, Math.max(0, end));
        if (line < 0) line = -line - 2;
        range.el = line; range.ec = Math.max(0, end) - lines[line];
        return range;
    }

    @Override public void enterType(ISourceElementRequestor.TypeInfo type) {
        Map<String, Object> row = new LinkedHashMap<>();
        row.put("parent", stack.isEmpty() ? -1 : stack.peek());
        row.put("name", new String(type.name));
        row.put("anonymous", (type.node.bits & 512) != 0);
        row.put("local", (type.node.bits & 256) != 0);
        row.put("start", type.declarationStart);
        if (includeMethods) row.put("methods", new ArrayList<Map<String, Object>>());
        row.put("nameRange", range(type.nameSourceStart, type.nameSourceEnd + 1));
        types.add(row);
        stack.push(types.size() - 1);
    }

    @Override public void exitType(int end) {
        Map<String, Object> row = types.get(stack.pop());
        row.put("range", range((Integer) row.remove("start"), end + 1));
    }

    @Override public void enterMethod(ISourceElementRequestor.MethodInfo method) {
        if (!includeMethods) return;
        Map<String, Object> row = new LinkedHashMap<>();
        row.put("name", new String(method.name));
        row.put("constructor", method.isConstructor);
        row.put("start", method.declarationStart);
        row.put("nameRange", range(method.nameSourceStart, method.nameSourceEnd + 1));
        row.put("parameters", method.parameterTypes == null ? List.of()
                : Arrays.stream(method.parameterTypes).map(String::new).toList());
        methods.push(row);
        if (!stack.isEmpty()) {
            @SuppressWarnings("unchecked") var members = (List<Map<String, Object>>) types.get(stack.peek()).get("methods");
            members.add(row);
        }
    }
    @Override public void enterConstructor(ISourceElementRequestor.MethodInfo method) { enterMethod(method); }
    @Override public void exitMethod(int end, org.eclipse.jdt.internal.compiler.ast.Expression value) {
        if (!includeMethods) return;
        Map<String, Object> row = methods.pop();
        row.put("range", range((Integer) row.remove("start"), end + 1));
    }
    @Override public void exitConstructor(int end) { exitMethod(end, null); }

    static List<Map<String, Object>> types(String source, String unitName, String sourceLevel) {
        return types(source, unitName, sourceLevel, false);
    }

    static List<Map<String, Object>> types(String source, String unitName, String sourceLevel, boolean includeMethods) {
        var requestor = new SourceOutlineService(source, includeMethods);
        var parser = new SourceElementParser(requestor, new DefaultProblemFactory(),
                new CompilerOptions(BridgeOptions.map(sourceLevel)), true, true);
        parser.javadocParser.checkDocComment = false;
        parser.parseCompilationUnit(new CompilationUnit(source.toCharArray(), unitName, "UTF-8"), true, null);
        return requestor.types;
    }

    /**
     * The type outline of a resolved unit, from the tree its compiler already built:
     * what {@link #types} reports, without parsing the source a second time. The
     * same notifier walks the tree; only what it reports about methods and fields
     * needs positions that a plain parse does not keep, so this gives types alone.
     * Null when the unit carries no compiler tree.
     */
    static List<Map<String, Object>> typesOf(org.eclipse.jdt.core.dom.CompilationUnit unit, String source) {
        if (!(CompilerAstFacts.node(unit)
                instanceof org.eclipse.jdt.internal.compiler.ast.CompilationUnitDeclaration compiled)) {
            return null;
        }
        var requestor = new SourceOutlineService(source, false);
        new org.eclipse.jdt.internal.compiler.SourceElementNotifier(requestor, true).notifySourceElementRequestor(
                compiled, 0, source.length(), false,
                new org.eclipse.jdt.internal.compiler.util.HashtableOfObjectToInt(), new java.util.HashMap<>());
        return requestor.types;
    }
}
