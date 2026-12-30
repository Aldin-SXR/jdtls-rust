package com.jdtls.ecjbridge;

import java.io.IOException;
import java.util.Collection;
import java.util.List;
import java.util.function.Function;

import org.eclipse.jdt.internal.compiler.batch.FileSystem;
import org.eclipse.jdt.internal.compiler.env.IModule;
import org.eclipse.jdt.internal.compiler.env.NameEnvironmentAnswer;
import org.eclipse.jdt.internal.core.builder.ClasspathJrt;
import org.eclipse.jdt.internal.core.builder.ClasspathLocation;

/** Adapt JDT's compiler runtime lookup to the standalone DOM resolver. */
public final class SearchRuntimeClasspath implements FileSystem.Classpath {
    private final FileSystem.Classpath original;
    private final ClasspathJrt runtime;

    public SearchRuntimeClasspath(FileSystem.Classpath original, String release) {
        this.original = original;
        try {
            // JavaSearchNameEnvironment supplies the compliance to forJrtSystem only
            // when the project's compiler.release option is enabled (JDT Core 3.48).
            runtime = ClasspathLocation.forJrtSystem(original.getPath(), null, null, release);
        } catch (org.eclipse.core.runtime.CoreException failure) {
            throw new IllegalStateException("cannot open search compiler runtime", failure);
        }
    }

    @Override public NameEnvironmentAnswer findClass(char[] name, String pkg, String module, String qualified) {
        return findClass(name, pkg, module, qualified, false);
    }
    @Override public NameEnvironmentAnswer findClass(char[] name, String pkg, String module, String qualified, boolean binaryOnly) {
        return runtime.findClass(name, pkg, module, qualified, binaryOnly, null);
    }
    @Override public boolean isPackage(String pkg, String module) { return runtime.isPackage(pkg, module); }
    @Override public char[][] getModulesDeclaringPackage(String pkg, String module) { return runtime.getModulesDeclaringPackage(pkg, module); }
    @Override public boolean hasCompilationUnit(String pkg, String module) { return runtime.hasCompilationUnit(pkg, module); }
    @Override public boolean hasModule() { return runtime.hasModule(); }
    @Override public IModule getModule(char[] name) { return runtime.getModule(name); }
    @Override public IModule getModule() { return runtime.getModule(); }
    @Override public Collection<String> getModuleNames(Collection<String> limits) { return runtime.getModuleNames(limits); }
    @Override public Collection<String> getModuleNames(Collection<String> limits, Function<String, IModule> modules) {
        return runtime.getModuleNames(limits);
    }
    @Override public char[][] listPackages() { return runtime.listPackages(); }
    @Override public char[][][] findTypeNames(String pkg, String module) { return original.findTypeNames(pkg, module); }
    @Override public List<FileSystem.Classpath> fetchLinkedJars(FileSystem.ClasspathSectionProblemReporter reporter) { return null; }
    @Override public void reset() { runtime.reset(); }
    @Override public char[] normalizedPath() { return original.normalizedPath(); }
    @Override public String getPath() { return original.getPath(); }
    @Override public void initialize() throws IOException { original.initialize(); }
    @Override public boolean hasAnnotationFileFor(String name) { return original.hasAnnotationFileFor(name); }
    @Override public void acceptModule(IModule module) { runtime.setModule(module); }
    @Override public PathKind getPathKind() { return original.getPathKind(); }
    @Override public void setPathKind(PathKind kind) { original.setPathKind(kind); }
    @Override public String getDestinationPath() { return original.getDestinationPath(); }
}
