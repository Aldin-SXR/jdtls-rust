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

/** Native declaration facts, including declarations produced by compiler agents. */
final class SourceDeclarationsService extends SourceElementRequestorAdapter {
    private final List<Map<String, Object>> methods = new ArrayList<>();
    private final Deque<Integer> types = new ArrayDeque<>();
    private final Deque<Map<String, Object>> activeMethods = new ArrayDeque<>();

    @Override public void enterType(ISourceElementRequestor.TypeInfo type) {
        types.push(type.nameSourceStart);
    }

    @Override public void exitType(int end) {
        types.pop();
    }

    @Override public void enterMethod(ISourceElementRequestor.MethodInfo method) {
        Map<String, Object> row = new LinkedHashMap<>();
        row.put("ownerNameStart", types.isEmpty() ? -1 : types.peek());
        row.put("name", new String(method.name));
        row.put("constructor", method.isConstructor);
        row.put("flags", method.modifiers);
        row.put("sourceStart", method.declarationStart);
        row.put("nameStart", method.nameSourceStart);
        row.put("nameEnd", method.nameSourceEnd + 1);
        row.put("returnType", method.returnType == null ? null : new String(method.returnType));
        row.put("parameters", method.parameterTypes == null ? List.of()
            : Arrays.stream(method.parameterTypes).map(String::new).toList());
        row.put("typeParameters", method.typeParameters == null ? List.of()
            : Arrays.stream(method.typeParameters).map(p -> new String(p.name)).toList());
        activeMethods.push(row);
        methods.add(row);
    }

    @Override public void enterConstructor(ISourceElementRequestor.MethodInfo method) {
        enterMethod(method);
    }

    @Override public void exitMethod(int end, org.eclipse.jdt.internal.compiler.ast.Expression value) {
        activeMethods.pop().put("sourceEnd", end + 1);
    }

    @Override public void exitConstructor(int end) {
        exitMethod(end, null);
    }

    static Object declarations(String source, String unitName, String sourceLevel) {
        if (source == null) return Map.of("methods", List.of());
        var requestor = new SourceDeclarationsService();
        var parser = new SourceElementParser(requestor, new DefaultProblemFactory(),
            new CompilerOptions(BridgeOptions.map(sourceLevel)), true, true);
        parser.javadocParser.checkDocComment = false;
        parser.parseCompilationUnit(new CompilationUnit(source.toCharArray(), unitName, "UTF-8"), true, null);
        return Map.of("methods", requestor.methods);
    }
}
