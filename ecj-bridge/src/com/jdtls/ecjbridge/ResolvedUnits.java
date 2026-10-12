package com.jdtls.ecjbridge;

import java.util.ArrayList;
import java.util.Collection;
import java.util.HashMap;
import java.util.Iterator;
import java.util.LinkedHashMap;
import java.util.List;
import java.util.Map;
import java.util.Set;

import org.eclipse.jdt.core.dom.AbstractTypeDeclaration;
import org.eclipse.jdt.core.dom.CompilationUnit;
import org.eclipse.jdt.core.dom.ITypeBinding;
import org.eclipse.jdt.internal.compiler.env.INameEnvironment;
import org.eclipse.jdt.internal.compiler.env.NameEnvironmentAnswer;

/**
 * The resolved DOMs of a source set's files in one compiler environment, kept
 * while the sources are edited.
 *
 * <p>Each unit is resolved by its own compiler against the other sources as a
 * name environment, and the environment records which source files that
 * compiler read and what it could see of them (their {@link SourceSkeleton}).
 * A unit stays valid for another revision of the source set when its own text
 * is the same and every file it read still shows the same declarations: an edit
 * inside a method body invalidates the edited unit only, and an edit of a
 * declaration invalidates the units that read that file. Everything else is
 * neither parsed nor resolved again.
 *
 * <p>Units are shared by the requests and revisions of one source-set
 * {@linkplain SourceSet.Shape shape}: every use, including the lazy binding
 * resolution of a DOM, happens while holding the shape's monitor, after
 * {@link #bind} made the store current for the revision of the request.
 */
final class ResolvedUnits {
    /** {@code JDTLS_BRIDGE_NO_REUSE}: resolve every unit again for each revision of a source set. */
    static final boolean DISABLED = System.getenv("JDTLS_BRIDGE_NO_REUSE") != null;
    /** Total source length of the units kept; beyond it the least recently used are dropped. */
    private static final long MAX_CHARACTERS = 48L << 20;

    /** A resolved unit and what its compiler read. */
    static final class Resolved {
        final NavigationDataService.Unit unit;
        /** Keys of the top-level types the unit declares. */
        final List<String> typeKeys;
        private final ResolvedUnits.Recording environment;
        /** What the semantic index recorded for this unit (see {@code SemanticIndexService}). */
        Object indexed;
        /** {@link ResolvedUnits#namesConcealed}, once asked. */
        private Boolean namesConcealed;

        Resolved(NavigationDataService.Unit unit, Recording environment) {
            this.unit = unit;
            this.environment = environment;
            List<String> keys = new ArrayList<>();
            for (Object type : unit.cu.types()) {
                ITypeBinding binding = ((AbstractTypeDeclaration) type).resolveBinding();
                if (binding != null) keys.add(binding.getTypeDeclaration().getKey());
            }
            this.typeKeys = keys;
        }
    }

    /**
     * The name environment of one unit's compiler: answers from the store's current
     * revision and remembers the source files it handed out. The compiler keeps it
     * for the lazy resolution of the unit's bindings, so files read later are
     * remembered as well.
     */
    private final class Recording implements INameEnvironment {
        /** Source uri → what the compiler saw of that file. */
        final Map<String, SourceSkeleton.Signature> read = new java.util.concurrent.ConcurrentHashMap<>();
        /** The unit this compiler resolved, once it is one of the store's units. */
        volatile Resolved owner;

        private NameEnvironmentAnswer record(NameEnvironmentAnswer answer) {
            if (answer != null && answer.getCompilationUnit() instanceof InMemoryCompilationUnit unit
                    && read.putIfAbsent(unit.uri(), SourceSkeleton.of(unit.source())) == null) {
                Resolved resolved = owner;
                // A file read after the unit was resolved (lazy bindings): the caller
                // holds the shape's monitor, like every user of a resolved unit.
                if (resolved != null) readers.computeIfAbsent(unit.uri(), uri -> new java.util.HashSet<>()).add(resolved);
            }
            return answer;
        }

        @Override
        public NameEnvironmentAnswer findType(char[][] compoundTypeName) {
            return record(environment.findType(compoundTypeName));
        }

        @Override
        public NameEnvironmentAnswer findType(char[] typeName, char[][] packageName) {
            return record(environment.findType(typeName, packageName));
        }

        @Override
        public boolean isPackage(char[][] parentPackageName, char[] packageName) {
            return environment.isPackage(parentPackageName, packageName);
        }

        @Override
        public void cleanup() {
            // The environment outlives the compilation: nothing to release.
        }
    }

    /**
     * Whether units resolved here see the same library classes as a batch resolved by
     * {@code ASTParser} for the current request. The parser puts the running JVM's
     * classes before the classpath (unless the project brings its own runtime), the
     * in-memory environment after it, and only when the project asks for them: the two
     * agree when the runtime is the project's own, or when the running JVM is used and
     * the classpath does not define the same classes again (an rt.jar or a stub
     * library). Services that replace a batch by these units check this first.
     */
    static boolean sameLibrariesAsParser(List<String> classpath) {
        if ("true".equals(BridgeOptions.current().get("jdtls.bridge.explicitRuntime"))) return true;
        return BridgeOptions.includeRunningVM() && !AstBindingsService.hasBootClasses(classpath);
    }

    private final List<String> classpath;
    private final Map<String, String> options;
    private Map<String, String> files;
    /** The name environment of the current revision: every unit's compiler answers from it. */
    private volatile SourceIndexNameEnvironment environment;
    /** Source uri → the units whose compilers read that file. */
    private final Map<String, Set<Resolved>> readers = new HashMap<>();
    /** uri → unit, least recently used first. */
    private final LinkedHashMap<String, Resolved> units = new LinkedHashMap<>(64, 0.75f, true);
    /** Top-level type key → uri of the resolved unit declaring it. */
    private final Map<String, String> owners = new HashMap<>();
    private long characters;
    /** A unit of the current revision could not be resolved. */
    private boolean failed;
    /**
     * Facts about the libraries of this environment that any unit's bindings give
     * identically (see {@link #libraryFacts}).
     */
    private final java.util.concurrent.ConcurrentHashMap<Object, Object> libraryFacts =
            new java.util.concurrent.ConcurrentHashMap<>();

    /** Compliance 9 and later: a batch compiler sees the JDK through its modules. */
    private final boolean modular;
    /** Package name → {@link InMemoryNameEnvironment#concealedRuntimePackage}. */
    private final java.util.concurrent.ConcurrentHashMap<String, Boolean> concealed =
            new java.util.concurrent.ConcurrentHashMap<>();

    private ResolvedUnits(Map<String, String> files, List<String> classpath, Map<String, String> options) {
        this.classpath = List.copyOf(classpath);
        this.options = Map.copyOf(options);
        this.modular = org.eclipse.jdt.internal.compiler.impl.CompilerOptions.versionToJdkLevel(
                options.get(org.eclipse.jdt.internal.compiler.impl.CompilerOptions.OPTION_Compliance))
                >= org.eclipse.jdt.internal.compiler.classfmt.ClassFileConstants.JDK9;
        this.files = files;
        this.environment = new SourceIndexNameEnvironment(files, this.classpath);
    }

    /**
     * The store of {@code files} for a classpath and option map, current for this
     * revision. {@code environment} identifies the classpath, options and library
     * states (see {@code CompilerSnapshotCache.Entry.environment}). The caller holds
     * the monitor of the shape when {@code files} is a {@link SourceSet}; any other
     * map gets a store of its own.
     */
    static ResolvedUnits of(Map<String, String> files, List<String> classpath, Map<String, String> options,
            Object environment) {
        if (!(files instanceof SourceSet set) || DISABLED || environment == null) {
            return new ResolvedUnits(files, classpath, options);
        }
        // The options are part of the key: users of one environment may resolve
        // with different ones (hover always reads documentation comments).
        ResolvedUnits store = set.shape().fact(List.of("resolved-units", environment, Map.copyOf(options)),
                () -> new ResolvedUnits(set, classpath, options));
        store.bind(set);
        return store;
    }

    /** Make the store current for {@code revision}: drop the units it invalidates, keep the others. */
    void bind(SourceSet revision) {
        if (revision == files) return;
        Set<String> changed = files instanceof SourceSet earlier ? revision.difference(earlier) : null;
        List<Resolved> invalid = new ArrayList<>();
        if (changed == null) {
            for (Resolved resolved : units.values()) {
                if (!valid(resolved, revision, null)) invalid.add(resolved);
            }
        } else {
            // Only the changed files and the units that read them can be affected.
            for (String uri : changed) {
                Resolved own = units.get(uri);
                if (own != null && !valid(own, revision, changed)) invalid.add(own);
                for (Resolved reader : readers.getOrDefault(uri, Set.of())) {
                    if (!valid(reader, revision, changed)) invalid.add(reader);
                }
            }
        }
        for (Resolved resolved : invalid) {
            if (units.remove(resolved.unit.uri, resolved)) forget(resolved);
        }
        files = revision;
        environment = new SourceIndexNameEnvironment(revision, classpath);
        failed = false;
    }

    private static boolean valid(Resolved resolved, SourceSet revision, Set<String> changed) {
        String uri = resolved.unit.uri;
        if (changed == null || changed.contains(uri)) {
            String text = revision.get(uri);
            if (text == null || !text.equals(resolved.unit.source)) return false;
        }
        for (Map.Entry<String, SourceSkeleton.Signature> read : resolved.environment.read.entrySet()) {
            if (changed != null && !changed.contains(read.getKey())) continue;
            String text = revision.get(read.getKey());
            if (text == null || !SourceSkeleton.of(text).equals(read.getValue())) return false;
        }
        return true;
    }

    private void forget(Resolved resolved) {
        characters -= resolved.unit.source.length();
        for (String key : resolved.typeKeys) {
            owners.remove(key, resolved.unit.uri);
        }
        resolved.environment.owner = null;
        for (String uri : resolved.environment.read.keySet()) {
            Set<Resolved> others = readers.get(uri);
            if (others != null && others.remove(resolved) && others.isEmpty()) readers.remove(uri);
        }
    }

    Map<String, String> files() {
        return files;
    }

    SourceIndexNameEnvironment environment() {
        return environment;
    }

    Map<String, String> options() {
        return options;
    }

    /**
     * A map for facts that depend on the libraries alone (descriptions of binary
     * types and members): every unit's compiler builds its own bindings for them,
     * but what is derived from those bindings is the same for all units and
     * revisions of this store, and is computed once.
     */
    java.util.concurrent.ConcurrentHashMap<Object, Object> libraryFacts() {
        return libraryFacts;
    }

    /**
     * Whether {@code resolved} names what a batch compiler could not: a package of the
     * JDK that its modules do not export, or a binary type of such a package. The
     * units' compilers do not apply modules; a batch does from compliance 9 on, and
     * reports those names as errors, so the two disagree about such a unit. Services
     * that replace a batch by these units give up on it. The caller is the only user
     * of the unit (it holds the shape's monitor or has just resolved it).
     */
    boolean namesConcealed(Resolved resolved) {
        if (!modular) return false;
        if (resolved.namesConcealed == null) {
            boolean[] found = new boolean[1];
            resolved.unit.cu.accept(new org.eclipse.jdt.core.dom.ASTVisitor(true) {
                @Override
                public boolean visit(org.eclipse.jdt.core.dom.SimpleName node) {
                    if (!found[0]) {
                        org.eclipse.jdt.core.dom.IBinding binding = node.resolveBinding();
                        found[0] = binding != null && conceals(binding);
                    }
                    return false;
                }
            });
            resolved.namesConcealed = found[0];
        }
        return resolved.namesConcealed;
    }

    private boolean conceals(org.eclipse.jdt.core.dom.IBinding binding) {
        org.eclipse.jdt.core.dom.IPackageBinding declaring = null;
        if (binding instanceof org.eclipse.jdt.core.dom.IPackageBinding named) {
            declaring = named;
        } else if (binding instanceof ITypeBinding type) {
            if (type.isArray()) type = type.getElementType();
            type = type.getTypeDeclaration();
            if (type != null && !type.isFromSource() && !type.isPrimitive()) declaring = type.getPackage();
        }
        if (declaring == null || declaring.isUnnamed()) return false;
        SourceIndexNameEnvironment current = environment;
        return concealed.computeIfAbsent(declaring.getName(),
                name -> current.concealedRuntimePackage(name.replace('.', '/')));
    }

    /** Whether a unit of the current revision could not be resolved. */
    boolean failed() {
        return failed;
    }

    /** The resolved unit of {@code uri}, or null when it has not been resolved. */
    Resolved get(String uri) {
        return units.get(uri);
    }

    boolean contains(String uri) {
        return units.containsKey(uri);
    }

    /** The uri of the resolved unit declaring the top-level type {@code key}, or null. */
    String ownerOf(String key) {
        return owners.get(key);
    }

    /** The unit of {@code uri}, resolved on demand; null when it cannot be resolved. */
    Resolved resolve(String uri) {
        Resolved resolved = resolveQuietly(uri);
        if (resolved == null) failed = true;
        return resolved;
    }

    /** As {@link #resolve}, without recording a failure for the other users of the store. */
    Resolved resolveQuietly(String uri) {
        Resolved resolved = units.get(uri);
        if (resolved != null) return resolved;
        String text = files.get(uri);
        resolved = text == null ? null : resolve(uri, text);
        if (resolved != null) {
            add(resolved);
            trim(Set.of(uri));
        }
        return resolved;
    }

    /**
     * Resolve the given units that are not resolved yet. Each has its own compiler,
     * so many are resolved on several threads; {@code each} then runs for every unit
     * of {@code uris} that is resolved (on those threads for the new ones).
     */
    void resolveAll(Collection<String> uris, java.util.function.Consumer<Resolved> each) {
        List<String> pending = new ArrayList<>();
        List<Resolved> known = new ArrayList<>();
        for (String uri : uris) {
            Resolved resolved = units.get(uri);
            if (resolved != null) {
                known.add(resolved);
            } else if (files.get(uri) != null && uri.endsWith(".java")) {
                pending.add(uri);
            }
        }
        java.util.function.Function<String, Resolved> one = uri -> {
            Resolved resolved = resolve(uri, files.get(uri));
            if (resolved != null && each != null) each.accept(resolved);
            return resolved;
        };
        List<Resolved> resolved = new ArrayList<>();
        if (pending.size() < PARALLEL_THRESHOLD || WORKERS < 2) {
            for (String uri : pending) resolved.add(one.apply(uri));
        } else {
            // The request's thread state (compiler options, classpath) goes with the work.
            Map<String, String> requestOptions = BridgeOptions.current();
            List<java.util.concurrent.Callable<Resolved>> tasks = new ArrayList<>();
            for (String uri : pending) {
                tasks.add(() -> {
                    Map<String, String> previous = BridgeOptions.current();
                    BridgeOptions.setCurrent(requestOptions);
                    try {
                        return one.apply(uri);
                    } finally {
                        BridgeOptions.setCurrent(previous);
                    }
                });
            }
            try {
                for (java.util.concurrent.Future<Resolved> future : POOL.invokeAll(tasks)) {
                    try {
                        resolved.add(future.get());
                    } catch (java.util.concurrent.ExecutionException e) {
                        resolved.add(null);
                    }
                }
            } catch (InterruptedException e) {
                Thread.currentThread().interrupt();
                throw new IllegalStateException(e);
            }
        }
        for (Resolved unit : resolved) {
            if (unit == null) {
                failed = true;
            } else {
                add(unit);
            }
        }
        if (each != null) {
            for (Resolved unit : known) each.accept(unit);
        }
        trim(uris instanceof Set<String> set ? set : new java.util.HashSet<>(uris));
    }

    private static final int PARALLEL_THRESHOLD = 8;
    private static final int WORKERS = Math.max(1, Math.min(8, Runtime.getRuntime().availableProcessors() / 2));
    private static final java.util.concurrent.ExecutorService POOL = java.util.concurrent.Executors.newFixedThreadPool(
            WORKERS, runnable -> {
                Thread thread = new Thread(runnable, "ecj-resolve");
                thread.setDaemon(true);
                return thread;
            });

    private Resolved resolve(String uri, String text) {
        if (!uri.endsWith(".java")) return null;
        Recording recording = new Recording();
        CompilationUnit cu;
        try {
            cu = org.eclipse.jdt.core.dom.BridgeDomResolver.resolve(recording, new InMemoryCompilationUnit(uri, text),
                    new HashMap<>(options));
        } catch (RuntimeException e) {
            return null;
        }
        if (cu == null) return null;
        NavigationDataService.Unit unit = new NavigationDataService.Unit();
        unit.uri = uri;
        unit.source = text;
        unit.cu = cu;
        unit.lineStarts = NavigationDataService.lineStarts(text);
        return new Resolved(unit, recording);
    }

    private void add(Resolved resolved) {
        Resolved previous = units.put(resolved.unit.uri, resolved);
        if (previous != null) forget(previous);
        characters += resolved.unit.source.length();
        for (String key : resolved.typeKeys) {
            owners.putIfAbsent(key, resolved.unit.uri);
        }
        resolved.environment.owner = resolved;
        for (String uri : resolved.environment.read.keySet()) {
            readers.computeIfAbsent(uri, read -> new java.util.HashSet<>()).add(resolved);
        }
    }

    /** Drop the least recently used units beyond the size bound, never those in {@code keep}. */
    private void trim(Set<String> keep) {
        if (characters <= MAX_CHARACTERS) return;
        for (Iterator<Resolved> iterator = units.values().iterator(); iterator.hasNext() && characters > MAX_CHARACTERS;) {
            Resolved resolved = iterator.next();
            if (keep.contains(resolved.unit.uri)) continue;
            iterator.remove();
            forget(resolved);
        }
    }
}
