package com.jdtls.ecjbridge;

import org.eclipse.jdt.internal.compiler.env.ICompilationUnit;

import java.io.File;
import java.net.URI;

/**
 * An ICompilationUnit whose source lives entirely in memory.
 * ECJ uses this to compile source code without touching the filesystem.
 */
public class InMemoryCompilationUnit implements ICompilationUnit {

    private final String uri;
    private final String source;
    private final char[] fileName;

    /** Expected package (JDT package fragment), or null for no check. */
    private char[][] packageName;

    public InMemoryCompilationUnit(String uri, String source) {
        this(uri, source, null);
    }

    public InMemoryCompilationUnit(String uri, String source, String expectedPackage) {
        this(uri, source, uriToFileName(uri), expectedPackage);
    }

    /** A unit with an explicit file name (e.g. attached class-file source). */
    public static InMemoryCompilationUnit withFileName(String uri, String source, String fileName) {
        return new InMemoryCompilationUnit(uri, source, fileName, null);
    }

    private InMemoryCompilationUnit(String uri, String source, String fileName, String expectedPackage) {
        this(uri, source, fileName.toCharArray(), expectedPackage);
    }

    private InMemoryCompilationUnit(String uri, String source, char[] fileName, String expectedPackage) {
        this.uri = uri;
        this.source = source;
        this.fileName = fileName;
        this.packageName = expectedPackage == null ? null
                : expectedPackage.isEmpty() ? org.eclipse.jdt.core.compiler.CharOperation.NO_CHAR_CHAR
                : org.eclipse.jdt.core.compiler.CharOperation.splitOn('.', expectedPackage.toCharArray());
    }

    String uri() {
        return uri;
    }

    String source() {
        return source;
    }

    /** The named module this unit belongs to, or null for the unnamed module. */
    private char[] moduleName;

    public InMemoryCompilationUnit withModule(String module) {
        this.moduleName = module == null ? null : module.toCharArray();
        return this;
    }

    @Override
    public char[] getModuleName() {
        return moduleName;
    }

    @Override
    public char[] getContents() {
        return source.toCharArray();
    }

    @Override
    public char[] getFileName() {
        return fileName;
    }

    @Override
    public char[] getMainTypeName() {
        // Extract file name without extension and path
        String name = new String(fileName);
        int sep = Math.max(name.lastIndexOf('/'), name.lastIndexOf('\\'));
        String base = name.substring(sep + 1);
        if (base.endsWith(".java")) {
            base = base.substring(0, base.length() - 5);
        }
        return base.toCharArray();
    }

    /** Set the package the unit belongs to (dotted, "" for the default package). */
    public InMemoryCompilationUnit withPackage(String dotted) {
        if (dotted != null) {
            this.packageName = dotted.isEmpty() ? new char[0][]
                    : org.eclipse.jdt.core.compiler.CharOperation.splitOn('.', dotted.toCharArray());
        }
        return this;
    }

    @Override
    public char[][] getPackageName() {
        // null: no expected package (ECJ then takes the declared one).
        return packageName;
    }

    @Override
    public org.eclipse.jdt.internal.compiler.lookup.ModuleBinding module(
            org.eclipse.jdt.internal.compiler.lookup.LookupEnvironment environment) {
        // Workspace sources live in the unnamed module (ECJ >= 3.40 reports
        // "module not found" for a null module name otherwise). A unit of a source module
        // (see ModularNameEnvironment) belongs to that module.
        if (moduleName != null) {
            org.eclipse.jdt.internal.compiler.lookup.ModuleBinding module = environment.getModule(moduleName);
            if (module != null) return module;
        }
        return environment.UnNamedModule;
    }

    @Override
    public boolean ignoreOptionalProblems() {
        return false;
    }

    /** uri → file name: units are created for the same uris on every request. */
    private static final java.util.concurrent.ConcurrentHashMap<String, String> FILE_NAMES =
            new java.util.concurrent.ConcurrentHashMap<>();

    private static char[] uriToFileName(String uriStr) {
        String name = FILE_NAMES.get(uriStr);
        if (name == null) {
            name = uriStr;
            try {
                String path = new URI(uriStr).getPath();
                if (path != null) name = path;
            } catch (Exception ignored) {}
            if (FILE_NAMES.size() > 100_000) FILE_NAMES.clear();
            FILE_NAMES.put(uriStr, name);
        }
        return name.toCharArray();
    }
}
