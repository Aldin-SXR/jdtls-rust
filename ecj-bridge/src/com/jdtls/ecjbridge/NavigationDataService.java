package com.jdtls.ecjbridge;

import java.io.IOException;
import java.nio.charset.StandardCharsets;
import java.nio.file.Files;
import java.nio.file.Path;
import java.util.ArrayList;
import java.util.Arrays;
import java.util.Collections;
import java.util.Comparator;
import java.util.HashMap;
import java.util.HashSet;
import java.util.LinkedHashSet;
import java.util.List;
import java.util.LinkedHashMap;
import java.util.Map;
import java.util.Set;
import java.util.regex.Matcher;
import java.util.regex.Pattern;

import org.eclipse.jdt.core.dom.*;

import com.jdtls.ecjbridge.ClassFileService.ClassFileDesc;

/**
 * Binding-resolution data for navigation (jdt.ls
 * {@code NavigateToDefinitionHandler}, {@code NavigateToTypeDefinitionHandler},
 * {@code NavigateToDeclarationHandler}, {@code ImplementationsHandler},
 * {@code ReferencesHandler}, {@code DocumentHighlightHandler}).
 *
 * All project units are resolved together in one batch (shared bindings),
 * so cross-file bindings are exact.  Results are raw locations — a source
 * URI or a class-file descriptor plus a range — and the Rust server turns
 * them into LSP locations (jdt:// URIs, null/empty semantics, preferences).
 */
final class NavigationDataService {
    private static final CompilerSnapshotCache<Units> SNAPSHOTS = new CompilerSnapshotCache<>();

    // ── Protocol ──────────────────────────────────────────────────────────

    public static class RawLocation {
        public String uri;
        public ClassFileDesc classFile;
        public String binarySourceIdentity;
        public Map<String, Object> binaryClassFacts;
        public Map<String, Object> binaryMember;
        public boolean binaryRangeUnavailable;
        public int startLine, startChar, endLine, endChar;
        /** Highlight kind: 1=Text 2=Read 3=Write (0 for plain locations). */
        public int kind;
        /** superImplementation: the declaring type and name of the overridden method. */
        public String displayName;
        /** Raw DOM ancestry of an attached-source occurrence, outermost first. */
        public List<Map<String, Object>> syntaxAncestors = List.of();
        public int startOffset;
        public Integer compilerNodeEnd;
        public boolean javadoc;
        public boolean defaultConstructor;
        public int searchIndex;
        public SemanticIndexService.Elem enclosingMember;
        public List<Map<String, Object>> lambdaAncestors = List.of();
    }

    public static class NavDataResponse extends BridgeProtocol.Response {
        public List<RawLocation> locations;
        /** {@code true} when the handler's answer is {@code null} rather than empty. */
        public boolean nullResult;
        /** references: the searched elements ("<includeDeclaration>|<key>"). */
        public List<String> searchKeys;
        /** references: library roots searched. */
        public List<String> scannedLibraries;
        /** references: every searched element is declared in this project's sources. */
        public boolean sourceElements;
        /** Compiler outline facts of attached library sources searched. */
        public Map<String, List<Map<String, Object>>> sourceOutlines = Map.of();
        public Map<String, Map<String, Object>> binarySourceTypes = Map.of();

        NavDataResponse(long id, List<RawLocation> locations, boolean nullResult) {
            this.id = id;
            this.method = "navData";
            this.locations = locations;
            this.nullResult = nullResult;
        }
    }

    public static class ClassFileContentsResponse extends BridgeProtocol.Response {
        public String contents;
        public boolean attachedSource;
        public boolean available;
        public int[] rawLineMappings;

        ClassFileContentsResponse(long id, String contents) {
            this.id = id;
            this.method = "classFileContents";
            this.contents = contents;
        }
    }

    public static class ClassFileInfoResponse extends BridgeProtocol.Response {
        public ClassFileDesc classFile;
        public String sourceUri;

        ClassFileInfoResponse(long id, ClassFileDesc classFile, String sourceUri) {
            this.id = id;
            this.method = "classFileInfo";
            this.classFile = classFile;
            this.sourceUri = sourceUri;
        }
    }

    /** Request-scoped options. */
    static final class Options {
        boolean includeClassFiles;
        boolean includeMemberOutlines;
        boolean includeDecompiled = true;
        boolean includeDeclaration;
        boolean includeAccessors = true;
        Map<String, String> attachments = Map.of();
        List<String> classpath = List.of();
        List<String> searchClasspath;
        /** Library roots searched for references, in order ("jrt" = the JDK). */
        List<String> libraries;
        /** Library roots already searched (by another project). */
        Set<String> skipLibraries = Set.of();
        Set<String> systemModules;
        String sourceLevel;
    }

    // ── Units ─────────────────────────────────────────────────────────────

    static final class Unit {
        String uri;
        ClassFileDesc classFile;
        String source;
        CompilationUnit cu;
        int[] lineStarts;
        final Map<ASTNode, Integer> compilerBits = new java.util.IdentityHashMap<>();

        boolean isClassFile() {
            return classFile != null;
        }

        RawLocation location(int offset, int length) {
            RawLocation l = new RawLocation();
            if (classFile != null) {
                l.classFile = classFile;
            } else {
                l.uri = uri;
            }
            int[] s = lineCol(offset);
            int[] e = lineCol(offset + length);
            l.startLine = s[0];
            l.startChar = s[1];
            l.endLine = e[0];
            l.endChar = e[1];
            l.startOffset = offset;
            if (cu != null) {
                List<Map<String, Object>> ancestors = new ArrayList<>();
                ASTNode occurrence = NodeFinder.perform(cu, offset, 0);
                if (occurrence != null && CompilerAstFacts.typeNameNode(occurrence)
                        instanceof org.eclipse.jdt.internal.compiler.ast.TypeReference reference) l.compilerNodeEnd = reference.sourceEnd;
                for (ASTNode node = occurrence; node != null; node = node.getParent()) {
                    if (node instanceof Javadoc) l.javadoc = true;
                    if (node instanceof AbstractTypeDeclaration || node instanceof AnonymousClassDeclaration
                            || node instanceof MethodDeclaration || node instanceof FieldDeclaration
                            || node instanceof Initializer || node instanceof EnumConstantDeclaration
                            || node instanceof LambdaExpression || node instanceof TypeParameter
                            || node instanceof ClassInstanceCreation creation && creation.getAnonymousClassDeclaration() != null) {
                        Map<String, Object> span = new LinkedHashMap<>();
                        span.put("kind", node.getClass().getSimpleName());
                        span.put("start", node.getStartPosition());
                        span.put("compilerBits", compilerBits.computeIfAbsent(node, CompilerAstFacts::bits));
                        if (node instanceof ClassInstanceCreation creation) {
                            span.put("anonymous", true);
                            span.put("typeEnd", creation.getType().getStartPosition() + creation.getType().getLength());
                            if (CompilerAstFacts.node(creation.getAnonymousClassDeclaration())
                                    instanceof org.eclipse.jdt.internal.compiler.ast.TypeDeclaration declaration
                                    && declaration.methods != null) {
                                for (var method : declaration.methods) {
                                    if (method instanceof org.eclipse.jdt.internal.compiler.ast.Clinit) {
                                        span.put("clinitStart", method.declarationSourceStart);
                                        span.put("clinitEnd", method.declarationSourceEnd);
                                    }
                                }
                            }
                        }
                        if (CompilerAstFacts.node(node)
                                instanceof org.eclipse.jdt.internal.compiler.ast.TypeDeclaration declaration
                                && declaration.methods != null) {
                            for (var method : declaration.methods) {
                                if (method instanceof org.eclipse.jdt.internal.compiler.ast.Clinit
                                        && searchHasClinit(node, declaration, source)) {
                                    span.put("clinitStart", method.declarationSourceStart);
                                    span.put("clinitEnd", method.declarationSourceEnd);
                                }
                            }
                        }
                        if (node instanceof FieldDeclaration field && !field.fragments().isEmpty()
                                && CompilerAstFacts.node((ASTNode) field.fragments().get(0))
                                instanceof org.eclipse.jdt.internal.compiler.ast.FieldDeclaration declaration) {
                            span.put("headerEnd", declaration.endPart1Position);
                        }
                        if (node instanceof EnumConstantDeclaration
                                && CompilerAstFacts.node(node) instanceof org.eclipse.jdt.internal.compiler.ast.FieldDeclaration declaration) {
                            span.put("headerEnd", declaration.endPart1Position);
                        }
                        if (node instanceof MethodDeclaration method) {
                            span.put("name", method.getName().getIdentifier());
                            span.put("nameStart", method.getName().getStartPosition());
                            span.put("constructor", method.isConstructor());
                            List<String> parameters = new ArrayList<>();
                            for (Object parameter : method.parameters()) {
                                var declaration = (SingleVariableDeclaration) parameter;
                                Type type = declaration.getType();
                                while (type instanceof ParameterizedType parameterized) type = parameterized.getType();
                                parameters.add(syntaxTypeName(type) + "[]".repeat(declaration.extraDimensions().size()
                                        + (declaration.isVarargs() ? 1 : 0)));
                            }
                            span.put("parameters", parameters);
                        }
                        ITypeBinding type = node instanceof AbstractTypeDeclaration declaration ? declaration.resolveBinding()
                                : node instanceof AnonymousClassDeclaration declaration ? declaration.resolveBinding() : null;
                        if (type != null && type.getBinaryName() != null) {
                            span.put("binaryName", type.getBinaryName());
                            span.put("anonymous", type.isAnonymous());
                        }
                        if (node instanceof MethodDeclaration method && method.getBody() != null) {
                            span.put("bodyStart", method.getBody().getStartPosition());
                        }
                        ancestors.add(span);
                    }
                }
                Collections.reverse(ancestors);
                l.syntaxAncestors = ancestors;
            }
            return l;
        }

        /** {@code JDTUtils.toRange}: offset 0 and length 0 give the empty range at 0:0. */
        int[] lineCol(int offset) {
            offset = Math.max(0, Math.min(offset, source.length()));
            int line = Arrays.binarySearch(lineStarts, offset);
            if (line < 0) {
                line = -line - 2;
            }
            return new int[] { line, offset - lineStarts[line] };
        }

        int offset(int line, int character) {
            if (line < 0 || line >= lineStarts.length) {
                return -1;
            }
            int start = lineStarts[line];
            // JsonRpcHelpers.toOffset adds the column to the line offset;
            // it does not reject a column that crosses into a later line.
            int off = start + character;
            return off < 0 || off > source.length() ? -1 : off;
        }
    }

    private static boolean searchHasClinit(ASTNode node,
            org.eclipse.jdt.internal.compiler.ast.TypeDeclaration declaration, String source) {
        if ((declaration.bits & org.eclipse.jdt.internal.compiler.ast.ASTNode.IsLocalType) == 0
                || (declaration.bits & org.eclipse.jdt.internal.compiler.ast.ASTNode.IsAnonymousType) != 0) return true;
        if (declaration.fields != null) {
            for (var field : declaration.fields) {
                if ((field.modifiers & org.eclipse.jdt.internal.compiler.classfmt.ClassFileConstants.AccStatic) != 0) return true;
            }
        }
        if (org.eclipse.jdt.internal.compiler.ast.TypeDeclaration.kind(declaration.modifiers)
                != org.eclipse.jdt.internal.compiler.ast.TypeDeclaration.CLASS_DECL) return true;
        for (ASTNode parent = node.getParent(); parent != null; parent = parent.getParent()) {
            if (!(parent instanceof MethodDeclaration method)) continue;
            if (!(CompilerAstFacts.node(method)
                    instanceof org.eclipse.jdt.internal.compiler.ast.AbstractMethodDeclaration enclosing)) return true;
            // The DOM resolver's initial diet scan also sees assertions after
            // this declaration. MatchLocator's local declaration is created
            // with the assertion flag accumulated up to its closing brace.
            var scanner = org.eclipse.jdt.core.ToolFactory.createScanner(false, false, false,
                    org.eclipse.jdt.core.JavaCore.latestSupportedJavaVersion());
            scanner.setSource(source.toCharArray());
            scanner.resetTo(0, declaration.bodyEnd);
            try {
                int token;
                while ((token = scanner.getNextToken()) != org.eclipse.jdt.core.compiler.ITerminalSymbols.TokenNameEOF) {
                    if (token == org.eclipse.jdt.core.compiler.ITerminalSymbols.TokenNameassert) return true;
                }
                return false;
            } catch (org.eclipse.jdt.core.compiler.InvalidInputException invalid) { return true; }
        }
        return true;
    }

    static int[] lineStarts(String s) {
        List<Integer> starts = new ArrayList<>();
        starts.add(0);
        for (int i = 0; i < s.length(); i++) {
            char c = s.charAt(i);
            if (c == '\r') {
                if (i + 1 < s.length() && s.charAt(i + 1) == '\n') {
                    i++;
                }
                starts.add(i + 1);
            } else if (c == '\n') {
                starts.add(i + 1);
            }
        }
        int[] out = new int[starts.size()];
        for (int i = 0; i < out.length; i++) {
            out[i] = starts.get(i);
        }
        return out;
    }

    /** TypeReference.getTypeName without parameterization or type annotations. */
    private static String syntaxTypeName(Type type) {
        if (type instanceof ParameterizedType parameterized) return syntaxTypeName(parameterized.getType());
        if (type instanceof SimpleType simple) return simple.getName().getFullyQualifiedName();
        if (type instanceof PrimitiveType primitive) return primitive.getPrimitiveTypeCode().toString();
        if (type instanceof ArrayType array) return syntaxTypeName(array.getElementType()) + "[]".repeat(array.getDimensions());
        if (type instanceof QualifiedType qualified) return syntaxTypeName(qualified.getQualifier()) + "." + qualified.getName();
        if (type instanceof NameQualifiedType qualified) return qualified.getQualifier().getFullyQualifiedName() + "." + qualified.getName();
        return type.toString();
    }

    static final class Units {
        final List<Unit> list = new ArrayList<>();
        Unit target;
        Options options;
        /** Top-level type key → unit declaring it. */
        final Map<String, Unit> typeOwners = new HashMap<>();
        /** Elements searched by `references` ("<includeDeclaration>|<key>"). */
        final List<String> searched = new ArrayList<>();
        /** Signature of the parameterized type selected for `references`, else null. */
        String selectedSignature;
        /** Library roots searched by `references`. */
        final Set<String> scannedLibraries = new LinkedHashSet<>();
        final Map<String, List<Map<String, Object>>> sourceOutlines = new HashMap<>();
        final Map<String, Map<String, Object>> binarySourceTypes = new HashMap<>();
        boolean searchedSourceOnly = true;
        /** Bindings requested by key. */
        final Map<String, IBinding> keyBindings = new HashMap<>();
        /**
         * Targeted resolution: only the target unit is resolved up front and the
         * unit declaring a top-level source type is resolved when a binding
         * needs it. Null when every unit was resolved in one batch.
         */
        java.util.function.Function<ITypeBinding, Unit> lazyOwner;
        /** A lazily resolved answer could not be trusted: redo with a batch. */
        boolean fullParseRequired;
        /**
         * Targeted resolution: resolves the source units that mention one of the
         * given identifiers (all units for null) before they are searched.
         */
        java.util.function.Consumer<java.util.Set<String>> candidateLoader;

        void ensureCandidates(java.util.Set<String> identifiers) {
            if (candidateLoader != null) {
                candidateLoader.accept(identifiers);
            }
        }

        Unit ownerOf(ITypeBinding top) {
            String key = top.getKey();
            Unit owner = typeOwners.get(key);
            if (owner == null && lazyOwner != null) {
                owner = lazyOwner.apply(top);
                if (owner != null) {
                    typeOwners.put(key, owner);
                }
            }
            return owner;
        }

        List<Unit> sourceUnits() {
            List<Unit> out = new ArrayList<>();
            for (Unit u : list) {
                if (!u.isClassFile()) {
                    out.add(u);
                }
            }
            return out;
        }
    }

    /** Mutable search state stays per request; compiler DOMs are reused under
     * the snapshot entry's lock, including JDT's lazy binding resolution. */
    private static Units requestUnits(Units snapshot, Options options, String targetUri) {
        Units units = new Units();
        units.options = options;
        Map<Unit, Unit> copies = new java.util.IdentityHashMap<>();
        for (Unit previous : snapshot.list) {
            Unit unit = new Unit();
            unit.uri = previous.uri;
            unit.source = previous.source;
            unit.cu = previous.cu;
            unit.lineStarts = previous.lineStarts;
            units.list.add(unit);
            copies.put(previous, unit);
            if (unit.uri.equals(targetUri)) units.target = unit;
        }
        snapshot.typeOwners.forEach((key, unit) -> units.typeOwners.put(key, copies.get(unit)));
        units.keyBindings.putAll(snapshot.keyBindings);
        return units;
    }

    /** Read native source DOMs without sharing request-specific search state.
     * Consumers must return data, never DOM nodes or bindings outside the lock. */
    static <T> T withSourceSnapshot(BridgeProtocol.Request request, java.util.function.Function<Units, T> read) {
        Options options = options(request);
        Map<String, String> files = request.files == null ? Map.of() : request.files;
        var entry = SNAPSHOTS.entry(files, options.classpath, BridgeOptions.shared(options.sourceLevel), List.of());
        if (entry == null) return read.apply(parse(files, options, request.uri, null));
        synchronized (entry) {
            Units snapshot = entry.get(() -> parse(files, options, null, null));
            return read.apply(requestUnits(snapshot, options, request.uri));
        }
    }

    /**
     * Read the DOMs of {@code uris}, resolved against the other sources on demand, without
     * resolving the rest of the workspace. Null when they cannot be resolved this way, in
     * which case callers use {@link #withSourceSnapshot}. Consumers return data, never DOM
     * nodes or bindings, outside the call.
     */
    static <T> T withTargetedUnits(BridgeProtocol.Request request, Set<String> uris,
            java.util.function.Function<Map<String, CompilationUnit>, T> read) {
        Options options = options(request);
        Map<String, String> files = request.files == null ? Map.of() : request.files;
        var entry = TARGETED.entry(files, options.classpath, BridgeOptions.shared(options.sourceLevel), List.of());
        if (entry == null) {
            return readTargeted(new TargetedSnapshot(files, options, null), uris, read);
        }
        synchronized (entry.lock()) {
            TargetedSnapshot snapshot = entry.get(() -> new TargetedSnapshot(files, options, entry.environment()));
            snapshot.activate();
            return readTargeted(snapshot, uris, read);
        }
    }

    private static <T> T readTargeted(TargetedSnapshot snapshot, Set<String> uris,
            java.util.function.Function<Map<String, CompilationUnit>, T> read) {
        snapshot.store.resolveAll(uris, null);
        Map<String, CompilationUnit> units = new HashMap<>();
        for (String uri : uris) {
            ResolvedUnits.Resolved resolved = snapshot.store.get(uri);
            if (snapshot.untrusted() || resolved == null || snapshot.store.namesConcealed(resolved)) {
                return null;
            }
            units.put(uri, resolved.unit.cu);
        }
        return read.apply(units);
    }

    private static final Pattern TYPE_NAME = Pattern.compile("\\b(?:class|interface|enum|record)\\s+([A-Za-z_$][\\w$]*)");

    private static String fileNameFor(String uri, String source) {
        String path = uri;
        int q = path.indexOf('?');
        if (q >= 0) {
            path = path.substring(0, q);
        }
        String last = path.substring(path.lastIndexOf('/') + 1);
        try {
            last = java.net.URLDecoder.decode(last, StandardCharsets.UTF_8);
        } catch (Exception e) {
            // keep raw
        }
        if (last.endsWith(".java") && last.length() > 5) {
            return last;
        }
        Matcher m = TYPE_NAME.matcher(source);
        return m.find() ? m.group(1) + ".java" : "Unnamed.java";
    }

    /**
     * Resolve {@code files} (plus the class-file contents of {@code classFile},
     * when the request targets a class file) in one batch.
     */
    static Units parse(Map<String, String> files, Options options, String targetUri, ClassFileDesc classFile) {
        return parse(files, options, targetUri, classFile, List.of());
    }

    static Units parse(Map<String, String> files, Options options, String targetUri, ClassFileDesc classFile, List<String> bindingKeys) {
        Units units = new Units();
        units.options = options;
        List<String> uris = new ArrayList<>(files == null ? List.of() : files.keySet());
        Collections.sort(uris);
        // The mirror keeps the files of earlier parses: only changed sources
        // are written, and nothing is deleted per request.
        try (IncrementalSourceMirror mirror = IncrementalSourceMirror.acquire(uris)) {
            List<String> mirrored = new ArrayList<>();
            List<String> paths = new ArrayList<>();
            Map<String, Unit> byPath = new HashMap<>();
            for (String uri : uris) {
                String src = files.get(uri);
                if (src == null || !looksLikeJava(uri)) {
                    continue;
                }
                Unit u = new Unit();
                u.uri = uri;
                u.source = src;
                mirrored.add(uri);
                Path p = mirror.write(uri, mirror.slot(uri) + "/" + fileNameFor(uri, src), src);
                paths.add(p.toString());
                byPath.put(p.toString(), u);
                units.list.add(u);
                if (uri.equals(targetUri)) {
                    units.target = u;
                }
            }
            if (classFile != null) {
                String contents = ClassFileService.contents(classFile, options.attachments);
                if (contents != null && !contents.isBlank()) {
                    Unit u = new Unit();
                    u.classFile = classFile;
                    u.source = contents;
                    String classFileKey = "\0classfile";
                    mirrored.add(classFileKey);
                    Path p = mirror.write(classFileKey, "classfile" + ClassFileService.unitName(classFile), contents);
                    paths.add(p.toString());
                    byPath.put(p.toString(), u);
                    units.list.add(u);
                    units.target = u;
                }
            }
            mirror.retain(mirrored);
            if (paths.isEmpty()) {
                return units;
            }
            ASTParser parser = newParser(options);
            String[] encodings = new String[paths.size()];
            Arrays.fill(encodings, "UTF-8");
            parser.createASTs(paths.toArray(new String[0]), encodings, bindingKeys.toArray(new String[0]), new FileASTRequestor() {
                @Override
                public void acceptAST(String sourceFilePath, CompilationUnit ast) {
                    Unit u = byPath.get(sourceFilePath);
                    if (u == null) {
                        u = byPath.get(Path.of(sourceFilePath).toString());
                    }
                    if (u != null) {
                        u.cu = ast;
                    }
                }

                @Override
                public void acceptBinding(String bindingKey, IBinding binding) {
                    if (binding != null) {
                        units.keyBindings.put(bindingKey, binding);
                    }
                }
            }, null);
        } catch (IOException e) {
            throw new RuntimeException(e);
        }
        units.list.removeIf(u -> u.cu == null);
        for (Unit u : units.list) {
            u.lineStarts = lineStarts(u.source);
            for (Object t : u.cu.types()) {
                ITypeBinding b = ((AbstractTypeDeclaration) t).resolveBinding();
                if (b != null) {
                    units.typeOwners.putIfAbsent(b.getTypeDeclaration().getKey(), u);
                }
            }
        }
        if (units.target != null && units.target.cu == null) {
            units.target = null;
        }
        return units;
    }

    /**
     * Targeted resolution of one revision of a source set: units are resolved
     * against the other sources as a name environment, on demand, instead of all
     * files in one batch. The cost then follows the units a request touches, not
     * the project size. The resolved units live in a {@link ResolvedUnits} store that
     * the revisions of the source set share; callers hold the cache entry's lock for
     * the whole use of the DOMs (JDT binds lazily) and {@link #activate} the snapshot
     * first.
     */
    static final class TargetedSnapshot {
        final Map<String, String> files;
        final ResolvedUnits store;

        TargetedSnapshot(Map<String, String> files, Options options, Object environment) {
            this.files = files;
            this.store = ResolvedUnits.of(files, options.classpath, BridgeOptions.shared(options.sourceLevel), environment);
        }

        /** Make the shared store current for this revision: it may have served another one since. */
        void activate() {
            if (files instanceof SourceSet revision && store.files() != files) {
                store.bind(revision);
            }
        }

        /** A unit could not be resolved this way: requests must use a batch. */
        boolean untrusted() {
            return store.failed();
        }

        Unit unit(String uri) {
            ResolvedUnits.Resolved resolved = store.resolve(uri);
            return resolved == null ? null : resolved.unit;
        }

        /**
         * Resolve the units that mention one of {@code identifiers} (all for null), and
         * return the resolved units among them.
         */
        List<String> load(Set<String> identifiers) {
            List<String> candidates = new ArrayList<>();
            for (Map.Entry<String, String> file : files.entrySet()) {
                String uri = file.getKey();
                if (file.getValue() == null || !uri.endsWith(".java")) {
                    continue;
                }
                if (identifiers != null) {
                    Set<String> mentioned = IDENTIFIERS.get(file.getValue(), NavigationDataService::identifiersOf);
                    boolean candidate = false;
                    for (String identifier : identifiers) {
                        if (mentioned.contains(identifier)) {
                            candidate = true;
                            break;
                        }
                    }
                    if (!candidate) {
                        continue;
                    }
                }
                candidates.add(uri);
            }
            store.resolveAll(candidates, null);
            candidates.removeIf(uri -> !store.contains(uri));
            return candidates;
        }

        /** Request-scoped view: fresh unit wrappers over the shared compiler DOMs. */
        Units units(Options options, String targetUri) {
            if (unit(targetUri) == null) {
                return null;
            }
            Units units = new Units();
            units.options = options;
            Map<String, Unit> wrappers = new HashMap<>();
            // A request sees the units it asked for: its target, the owners of the
            // bindings it follows and the candidates of its searches. Wrapping every
            // resolved unit for each request made a definition cost as much as all
            // the units an earlier references search had loaded.
            java.util.function.Consumer<java.util.Collection<String>> adopt = uris -> {
                for (String uri : uris) {
                    ResolvedUnits.Resolved resolved = wrappers.containsKey(uri) ? null : store.get(uri);
                    if (resolved == null) {
                        continue;
                    }
                    // A batch reports an error where this unit resolved a name: it answers.
                    units.fullParseRequired |= store.namesConcealed(resolved);
                    Unit copy = new Unit();
                    copy.uri = resolved.unit.uri;
                    copy.source = resolved.unit.source;
                    copy.cu = resolved.unit.cu;
                    copy.lineStarts = resolved.unit.lineStarts;
                    units.list.add(copy);
                    wrappers.put(uri, copy);
                    for (String key : resolved.typeKeys) {
                        if (uri.equals(store.ownerOf(key))) {
                            units.typeOwners.putIfAbsent(key, copy);
                        }
                    }
                }
                // A batch lists its units by uri; searches report in that order.
                units.list.sort(Comparator.comparing(unit -> unit.uri));
                units.fullParseRequired |= untrusted();
            };
            adopt.accept(List.of(targetUri));
            units.target = wrappers.get(targetUri);
            units.candidateLoader = identifiers -> adopt.accept(load(identifiers));
            units.lazyOwner = top -> {
                if (!top.isFromSource()) {
                    return null;
                }
                String binaryName = top.getBinaryName();
                String uri = store.ownerOf(top.getKey());
                if (uri == null && binaryName != null) {
                    String declaring = store.environment().sourceUriOf(binaryName.replace('.', '/'));
                    if (declaring != null && unit(declaring) != null) {
                        uri = store.ownerOf(top.getKey());
                    }
                }
                if (uri == null) {
                    units.fullParseRequired = true;
                    return null;
                }
                adopt.accept(List.of(uri));
                return wrappers.get(uri);
            };
            return units;
        }
    }

    private static final CompilerSnapshotCache<TargetedSnapshot> TARGETED = new CompilerSnapshotCache<>();

    private static final ContentMemo<Set<String>> IDENTIFIERS = new ContentMemo<>(32L << 20);

    /** Every identifier-shaped word of a source text, comments included (Javadoc references). */
    private static Set<String> identifiersOf(String text) {
        Set<String> words = new HashSet<>();
        int n = text.length();
        int i = 0;
        while (i < n) {
            if (Character.isJavaIdentifierStart(text.charAt(i))) {
                int j = i + 1;
                while (j < n && Character.isJavaIdentifierPart(text.charAt(j))) {
                    j++;
                }
                words.add(text.substring(i, j));
                i = j;
            } else {
                i++;
            }
        }
        return Collections.unmodifiableSet(words);
    }

    /**
     * The identifiers a source file must contain to reference {@code element}; null
     * when that cannot be said (every file is then a candidate), empty when only
     * the declaring file can reference it.
     */
    private static final Set<String> IMPLICIT_SUPERCLASSES =
            Set.of("java.lang.Object", "java.lang.Enum", "java.lang.Record");

    private static Set<String> referenceIdentifiers(IBinding element) {
        if (element instanceof IVariableBinding variable) {
            return variable.isField() ? Set.of(variable.getName()) : Set.of();
        }
        if (element instanceof IMethodBinding method) {
            if (method.isConstructor()) {
                ITypeBinding declaring = method.getDeclaringClass();
                String name = declaring == null ? "" : declaring.getErasure().getName();
                // A class invokes its superclass constructor without writing it, and
                // names the superclass only when it has an `extends` clause: any class
                // extends Object, any enum Enum and any record Record without saying so.
                if (name.isEmpty() || IMPLICIT_SUPERCLASSES.contains(declaring.getErasure().getQualifiedName())) {
                    return null;
                }
                return Set.of(name);
            }
            return method.getName().isEmpty() ? null : Set.of(method.getName());
        }
        if (element instanceof ITypeBinding type) {
            if (type.isTypeVariable() || type.isLocal() || type.isAnonymous()) {
                return Set.of();
            }
            if (type.isPrimitive() || type.isArray() || type.isNullType() || type.isWildcardType() || type.isCapture()) {
                return null;
            }
            String name = type.getErasure().getTypeDeclaration().getName();
            // `var` stands for the inferred type in source.
            return name.isEmpty() ? null : Set.of(name, "var");
        }
        return null;
    }

    private static final java.util.Set<String> TARGETED_OPERATIONS =
            java.util.Set.of("definition", "typeDefinition", "declaration", "superImplementation", "highlight", "references",
                    "referenceTargets");
    private static final boolean VERIFY_TARGETED = System.getenv("JDTLS_NAV_VERIFY") != null;
    private static final boolean DISABLE_TARGETED = System.getenv("JDTLS_NAV_NO_TARGETED") != null;

    /** Operations that read only the target's bindings and declarations, over a plain classpath project. */
    private static boolean targetedEligible(BridgeProtocol.Request req, String op, Map<String, String> files,
            List<String> keys) {
        if (DISABLE_TARGETED || !TARGETED_OPERATIONS.contains(op) || !keys.isEmpty() || files == null
                || req.uri == null || !req.uri.endsWith(".java") || !files.containsKey(req.uri)) {
            return false;
        }
        for (String uri : files.keySet()) {
            // Named modules need the module-aware environment of a batch.
            if (uri.endsWith("/module-info.java")) {
                return false;
            }
        }
        return true;
    }

    private static boolean looksLikeJava(String uri) {
        String u = uri.toLowerCase();
        int q = u.indexOf('?');
        if (q >= 0) {
            u = u.substring(0, q);
        }
        return u.endsWith(".java") || !u.substring(u.lastIndexOf('/') + 1).contains(".");
    }

    static ASTParser newParser(Options options) {
        ASTParser parser = ASTParser.newParser(AST.getJLSLatest());
        parser.setKind(ASTParser.K_COMPILATION_UNIT);
        parser.setResolveBindings(true);
        parser.setBindingsRecovery(true);
        parser.setStatementsRecovery(true);
        parser.setCompilerOptions(BridgeOptions.map(options.sourceLevel));
        BridgeOptions.configureEnvironment(parser, options.classpath.toArray(new String[0]));
        return parser;
    }

    /** Parse a class file's contents on its own (no project sources). */
    static Unit parseClassFile(ClassFileDesc desc, Options options) {
        return parseClassFile(desc, options, true);
    }

    static Unit parseClassFile(ClassFileDesc desc, Options options, boolean recovery) {
        String contents = ClassFileService.contents(desc, options.attachments);
        if (contents == null || contents.isBlank()) {
            return null;
        }
        ASTParser parser = newParser(options);
        parser.setBindingsRecovery(recovery);
        parser.setStatementsRecovery(recovery);
        Map<String, String> compilerOptions = BridgeOptions.map(options.sourceLevel);
        compilerOptions.put("org.eclipse.jdt.core.compiler.ignoreUnnamedModuleForSplitPackage", "enabled");
        parser.setCompilerOptions(compilerOptions);
        AstBindingsService.inModule(parser, desc.module);
        parser.setSource(contents.toCharArray());
        parser.setUnitName(ClassFileService.unitName(desc));
        Unit u = new Unit();
        u.classFile = desc;
        u.source = contents;
        u.cu = (CompilationUnit) parser.createAST(null);
        u.lineStarts = lineStarts(contents);
        return u;
    }

    private static void deleteRecursively(Path p) {
        try (var s = Files.walk(p)) {
            s.sorted(Comparator.reverseOrder()).forEach(x -> {
                try {
                    Files.deleteIfExists(x);
                } catch (IOException e) {
                    // ignore
                }
            });
        } catch (IOException e) {
            // ignore
        }
    }

    // ── Bindings ──────────────────────────────────────────────────────────

    static IBinding normalize(IBinding b) {
        if (b instanceof IMethodBinding m) {
            return m.getMethodDeclaration();
        }
        if (b instanceof ITypeBinding t) {
            if (t.isCapture() || t.isWildcardType()) {
                ITypeBinding erasure = t.getErasure();
                return erasure == null ? t : erasure;
            }
            return t.getTypeDeclaration();
        }
        if (b instanceof IVariableBinding v) {
            return v.getVariableDeclaration();
        }
        return b;
    }

    static String key(IBinding b) {
        IBinding n = normalize(b);
        return n == null ? null : n.getKey();
    }

    /** {@code ICodeAssist.codeSelect(offset, 0)} for the name at {@code offset}. */
    static IBinding elementAt(Unit u, int offset) {
        if (u == null || offset < 0) {
            return null;
        }
        ASTNode node = NodeFinder.perform(u.cu, offset, 0);
        if (!(node instanceof SimpleName name)) {
            return null;
        }
        IBinding b = name.resolveBinding();
        if (b == null) {
            return null;
        }
        if (b instanceof IPackageBinding) {
            for (ASTNode parent = name.getParent(); parent != null; parent = parent.getParent()) {
                if (parent instanceof ImportDeclaration) return null;
            }
        }
        if (b instanceof IMethodBinding method && method.isSyntheticRecordMethod()
                && method.getParameterTypes().length == 0 && method.getDeclaringClass() != null) {
            for (IVariableBinding field : method.getDeclaringClass().getDeclaredFields()) {
                if (field.getName().equals(method.getName()) && !Modifier.isStatic(field.getModifiers())) {
                    b = field;
                    break;
                }
            }
        }
        // `new Foo()` selects the constructor when one is declared.
        ASTNode p = name.getParent();
        if (p instanceof SimpleType st) {
            ASTNode type = st.getParent() instanceof ParameterizedType pt ? pt : st;
            if (type.getParent() instanceof ClassInstanceCreation cic && cic.getType() == type) {
                IMethodBinding ctor = selectedConstructor(cic);
                if (ctor != null && !ctor.isDefaultConstructor() && ctor.getDeclaringClass() != null
                        && !ctor.getDeclaringClass().isEnum()) {
                    IMethodBinding decl = ctor.getMethodDeclaration();
                    if (declaredConstructor(decl)) {
                        b = decl;
                    }
                }
            }
        }
        return normalize(b);
    }

    /** SelectionOnQualifiedAllocationExpression selects the super constructor
     * of an anonymous class, or its interface when implementing an interface. */
    static IMethodBinding selectedConstructor(ClassInstanceCreation creation) {
        IMethodBinding constructor = creation.resolveConstructorBinding();
        if (constructor == null || creation.getAnonymousClassDeclaration() == null) return constructor;
        ITypeBinding base = creation.getType().resolveBinding();
        if (base == null || base.isInterface()) return null;
        for (IMethodBinding candidate : base.getDeclaredMethods()) {
            if (candidate.isConstructor() && sameErasures(candidate, constructor)) return candidate;
        }
        return null;
    }

    private static boolean declaredConstructor(IMethodBinding ctor) {
        // Binary types never have "default" constructors in the source sense,
        // so only treat source constructors with a declaration as selectable.
        return !ctor.isDefaultConstructor();
    }

    /** {@code ITypeRoot.getElementAt(offset)}: the innermost member containing the offset. */
    static IBinding memberAt(Unit u, int offset) {
        if (u == null || offset < 0) {
            return null;
        }
        ASTNode node = NodeFinder.perform(u.cu, offset, 0);
        while (node != null) {
            if (node instanceof MethodDeclaration md) {
                return normalize(md.resolveBinding());
            }
            if (node instanceof VariableDeclarationFragment vdf && vdf.getParent() instanceof FieldDeclaration) {
                return normalize(vdf.resolveBinding());
            }
            if (node instanceof FieldDeclaration fd && !fd.fragments().isEmpty()) {
                return normalize(((VariableDeclarationFragment) fd.fragments().get(0)).resolveBinding());
            }
            if (node instanceof EnumConstantDeclaration ecd) {
                return normalize(ecd.resolveVariable());
            }
            if (node instanceof AbstractTypeDeclaration td) {
                return normalize(td.resolveBinding());
            }
            if (node instanceof AnnotationTypeMemberDeclaration am) {
                return normalize(am.resolveBinding());
            }
            node = node.getParent();
        }
        return null;
    }

    static ITypeBinding declaringType(IBinding b) {
        if (b instanceof ITypeBinding t) {
            if (t.isTypeVariable()) {
                if (t.getDeclaringClass() != null) {
                    return t.getDeclaringClass();
                }
                return t.getDeclaringMethod() == null ? null : t.getDeclaringMethod().getDeclaringClass();
            }
            return t;
        }
        if (b instanceof IMethodBinding m) {
            return m.getDeclaringClass();
        }
        if (b instanceof IVariableBinding v) {
            if (v.isField()) {
                return v.getDeclaringClass();
            }
            IMethodBinding m = v.getDeclaringMethod();
            return m == null ? null : m.getDeclaringClass();
        }
        return null;
    }

    static ITypeBinding topLevel(ITypeBinding t) {
        if (t == null) {
            return null;
        }
        t = t.getTypeDeclaration();
        while (true) {
            ITypeBinding outer = t.getDeclaringClass();
            if (outer == null && t.getDeclaringMethod() != null) {
                outer = t.getDeclaringMethod().getDeclaringClass();
            }
            if (outer == null) {
                return t;
            }
            t = outer.getTypeDeclaration();
        }
    }

    /** The class file a binary element lives in (its own for types, the declaring type's otherwise). */
    static ITypeBinding classFileType(IBinding b) {
        ITypeBinding t = declaringType(b);
        if (t == null) {
            return null;
        }
        t = t.getTypeDeclaration();
        if (t.isArray()) {
            t = t.getElementType().getTypeDeclaration();
        }
        return t;
    }

    // ── Declarations ──────────────────────────────────────────────────────

    /** Declaration node of {@code key} in {@code cu}. */
    static ASTNode findDeclaration(CompilationUnit cu, String key) {
        if (cu == null || key == null) {
            return null;
        }
        ASTNode[] found = new ASTNode[1];
        cu.accept(new ASTVisitor(true) {
            private boolean check(ASTNode node, IBinding b) {
                if (found[0] != null) {
                    return false;
                }
                if (b != null && key.equals(key(b))) {
                    found[0] = node;
                    return false;
                }
                return true;
            }

            @Override public boolean visit(TypeDeclaration node) { return check(node, node.resolveBinding()); }
            @Override public boolean visit(EnumDeclaration node) { return check(node, node.resolveBinding()); }
            @Override public boolean visit(AnnotationTypeDeclaration node) { return check(node, node.resolveBinding()); }
            @Override public boolean visit(RecordDeclaration node) { return check(node, node.resolveBinding()); }
            @Override public boolean visit(AnonymousClassDeclaration node) { return check(node, node.resolveBinding()); }
            @Override public boolean visit(MethodDeclaration node) { return check(node, node.resolveBinding()); }
            @Override public boolean visit(AnnotationTypeMemberDeclaration node) { return check(node, node.resolveBinding()); }
            @Override public boolean visit(VariableDeclarationFragment node) { return check(node, node.resolveBinding()); }
            @Override public boolean visit(SingleVariableDeclaration node) {
                if (node.getParent() instanceof RecordDeclaration record && record.resolveBinding() != null) {
                    for (IVariableBinding field : record.resolveBinding().getDeclaredFields()) {
                        if (field.getName().equals(node.getName().getIdentifier()) && !check(node, field)) return false;
                    }
                }
                return check(node, node.resolveBinding());
            }
            @Override public boolean visit(EnumConstantDeclaration node) { return check(node, node.resolveVariable()); }
            @Override public boolean visit(TypeParameter node) { return check(node, node.resolveBinding()); }
        });
        return found[0];
    }

    /** Name-based fallback when keys differ between binary and source models. */
    static ASTNode findDeclarationByName(CompilationUnit cu, IBinding b) {
        if (cu == null) {
            return null;
        }
        String name = b.getName();
        ITypeBinding owner = declaringType(b);
        String ownerName = owner == null ? null : owner.getTypeDeclaration().getQualifiedName();
        ASTNode[] found = new ASTNode[1];
        cu.accept(new ASTVisitor() {
            @Override
            public boolean visit(MethodDeclaration node) {
                if (found[0] == null && b instanceof IMethodBinding m && node.getName().getIdentifier().equals(m.isConstructor() ? node.getName().getIdentifier() : name)
                        && m.isConstructor() == node.isConstructor() && node.parameters().size() == m.getParameterTypes().length
                        && ownerMatches(node)) {
                    IMethodBinding nb = node.resolveBinding();
                    if (nb == null || sameErasures(nb, m)) {
                        found[0] = node;
                    }
                }
                return found[0] == null;
            }

            @Override
            public boolean visit(VariableDeclarationFragment node) {
                if (found[0] == null && b instanceof IVariableBinding && node.getName().getIdentifier().equals(name)
                        && node.getParent() instanceof FieldDeclaration && ownerMatches(node)) {
                    found[0] = node;
                }
                return found[0] == null;
            }

            @Override
            public boolean visit(EnumConstantDeclaration node) {
                if (found[0] == null && b instanceof IVariableBinding && node.getName().getIdentifier().equals(name) && ownerMatches(node)) {
                    found[0] = node;
                }
                return found[0] == null;
            }

            @Override
            public boolean visit(TypeDeclaration node) {
                return typeVisit(node);
            }

            @Override
            public boolean visit(EnumDeclaration node) {
                return typeVisit(node);
            }

            @Override
            public boolean visit(AnnotationTypeDeclaration node) {
                return typeVisit(node);
            }

            @Override
            public boolean visit(RecordDeclaration node) {
                return typeVisit(node);
            }

            private boolean typeVisit(AbstractTypeDeclaration node) {
                if (found[0] == null && b instanceof ITypeBinding t && node.getName().getIdentifier().equals(t.getErasure().getName())) {
                    ITypeBinding nb = node.resolveBinding();
                    if (nb == null || nb.getQualifiedName().equals(t.getErasure().getQualifiedName())) {
                        found[0] = node;
                    }
                }
                return found[0] == null;
            }

            private boolean ownerMatches(ASTNode node) {
                if (ownerName == null) {
                    return true;
                }
                ASTNode p = node.getParent();
                while (p != null && !(p instanceof AbstractTypeDeclaration) && !(p instanceof AnonymousClassDeclaration)) {
                    p = p.getParent();
                }
                if (p instanceof AbstractTypeDeclaration td) {
                    ITypeBinding tb = td.resolveBinding();
                    return tb == null || tb.getQualifiedName().equals(ownerName);
                }
                return false;
            }
        });
        return found[0];
    }

    static boolean sameErasures(IMethodBinding a, IMethodBinding b) {
        ITypeBinding[] pa = a.getParameterTypes();
        ITypeBinding[] pb = b.getParameterTypes();
        if (pa.length != pb.length) {
            return false;
        }
        for (int i = 0; i < pa.length; i++) {
            if (!pa[i].getErasure().getQualifiedName().equals(pb[i].getErasure().getQualifiedName())) {
                return false;
            }
        }
        return true;
    }

    /** {@code JDTUtils.getNameRange}: the name node of a declaration. */
    static ASTNode nameNode(ASTNode decl) {
        if (decl instanceof AbstractTypeDeclaration td) {
            return td.getName();
        }
        if (decl instanceof AnonymousClassDeclaration acd && acd.getParent() instanceof ClassInstanceCreation cic) {
            return cic.getType();
        }
        if (decl instanceof MethodDeclaration md) {
            return md.getName();
        }
        if (decl instanceof AnnotationTypeMemberDeclaration am) {
            return am.getName();
        }
        if (decl instanceof VariableDeclaration vd) {
            return vd.getName();
        }
        if (decl instanceof EnumConstantDeclaration ecd) {
            return ecd.getName();
        }
        if (decl instanceof TypeParameter tp) {
            return tp.getName();
        }
        return decl;
    }

    static final class Located {
        Unit unit;
        ASTNode decl;
    }

    /** The source unit and declaration node of {@code b} among the parsed units. */
    static Located sourceDeclaration(Units units, IBinding b) {
        String key = key(b);
        if (key == null) {
            return null;
        }
        ITypeBinding top = topLevel(declaringType(b));
        List<Unit> candidates = new ArrayList<>();
        if (top != null) {
            Unit owner = units.ownerOf(top);
            if (owner != null) {
                candidates.add(owner);
            }
        }
        if (candidates.isEmpty() && (b instanceof IVariableBinding v && !v.isField() || b instanceof ITypeBinding t && (t.isLocal() || t.isAnonymous() || t.isTypeVariable()))) {
            candidates.addAll(units.list);
        }
        for (Unit u : candidates) {
            ASTNode decl = findDeclaration(u.cu, key);
            if (decl == null && top != null) {
                // Implicit members (default constructors, enum values()): the declaring type.
                ITypeBinding dt = declaringType(b);
                if (dt != null && !(b instanceof ITypeBinding)) {
                    decl = findDeclaration(u.cu, dt.getTypeDeclaration().getKey());
                }
            }
            if (decl != null) {
                Located l = new Located();
                l.unit = u;
                l.decl = decl;
                return l;
            }
        }
        return null;
    }

    /**
     * {@code NavigateToDefinitionHandler.computeDefinitionNavigation(element)}
     * (and the type-definition/declaration variants): the location of the
     * element's declaration in a source unit, in attached source, or in the
     * decompiled class file.
     */
    static RawLocation elementLocation(Units units, IBinding b, boolean decompiledWholeNode) {
        if (b == null || b instanceof IPackageBinding) {
            return null;
        }
        Located src = sourceDeclaration(units, b);
        if (src != null) {
            ASTNode name = nameNode(src.decl);
            if (b instanceof IMethodBinding method && src.decl instanceof MethodDeclaration && isGenerated(src.unit, src.decl, name)) {
                // JDTUtils.toLocation: a Lombok accessor leads to its field.
                IVariableBinding field = accessedField(method);
                ASTNode declaration = field == null ? null : findDeclaration(src.unit.cu, key(field));
                if (declaration != null) {
                    name = nameNode(declaration);
                }
            }
            return src.unit.location(name.getStartPosition(), name.getLength());
        }
        if (b instanceof IVariableBinding v && !v.isField() || b instanceof ITypeBinding t && t.isTypeVariable()) {
            return null;
        }
        ITypeBinding cfType = classFileType(b);
        if (cfType == null || cfType.isFromSource() && !isFromClassFileUnit(units, cfType) || cfType.isPrimitive() || cfType.isNullType()) {
            return null;
        }
        return binaryLocation(units.options, cfType, b, decompiledWholeNode);
    }

    /** The field {@code method} is the getter or setter of. */
    static IVariableBinding accessedField(IMethodBinding method) {
        ITypeBinding owner = method.getDeclaringClass().getTypeDeclaration();
        String accessor = key(method.getMethodDeclaration());
        for (IVariableBinding field : owner.getDeclaredFields()) {
            IMethodBinding getter = getter(field, owner), setter = setter(field, owner);
            if (getter != null && accessor.equals(key(getter)) || setter != null && accessor.equals(key(setter))) {
                return field;
            }
        }
        return null;
    }

    /** {@code JDTUtils.isGenerated}. */
    private static boolean isGenerated(Unit unit, ASTNode declaration, ASTNode name) {
        return LombokSupport.isGenerated(declaration, unit.source) || name.getLength() <= 0
                || name.getStartPosition() == declaration.getStartPosition() && name.getLength() == declaration.getLength();
    }

    private static boolean isFromClassFileUnit(Units units, ITypeBinding t) {
        Unit owner = units.ownerOf(topLevel(t));
        return owner != null && owner.isClassFile();
    }

    static ClassFileDesc classFileOf(Options options, ITypeBinding t) {
        String binary = t.getTypeDeclaration().getBinaryName();
        if (binary == null) {
            return null;
        }
        return ClassFileService.locate(options.classpath, binary);
    }

    /** Location of a binary element (requires class file content support). */
    static RawLocation binaryLocation(Options options, ITypeBinding cfType, IBinding b, boolean decompiledWholeNode) {
        if (!options.includeClassFiles) {
            return null;
        }
        ClassFileDesc desc = classFileOf(options, cfType);
        if (desc == null) {
            return null;
        }
        boolean attached = ClassFileService.hasAttachedSource(desc, options.attachments);
        if (!attached && !options.includeDecompiled) {
            return withBinaryFacts(emptyLocation(desc), desc, b);
        }
        Unit u = parseClassFile(desc, options);
        if (u == null) {
            return withBinaryFacts(emptyLocation(desc), desc, b);
        }
        ASTNode decl = findDeclaration(u.cu, key(b));
        if (decl == null) {
            decl = findDeclarationByName(u.cu, b);
        }
        if (decl == null) {
            return withBinaryFacts(emptyLocation(desc), desc, b);
        }
        if (!attached && decompiledWholeNode && decl instanceof MethodDeclaration) {
            return withBinaryFacts(u.location(decl.getStartPosition(), decl.getLength()), desc, b);
        }
        ASTNode name = nameNode(decl);
        return withBinaryFacts(u.location(name.getStartPosition(), name.getLength()), desc, b);
    }

    private static RawLocation withBinaryFacts(RawLocation location, ClassFileDesc desc, IBinding binding) {
        location.binaryClassFacts = ClassFileService.bytecodeFacts(desc);
        Map<String, Object> member = new java.util.LinkedHashMap<>();
        member.put("name", binding.getName());
        if (binding instanceof ITypeBinding) {
            member.put("kind", "type");
        } else if (binding instanceof IVariableBinding) {
            member.put("kind", "field");
        } else if (binding instanceof IMethodBinding method) {
            member.put("kind", "method");
            member.put("constructor", method.isConstructor());
            List<String> parameters = new ArrayList<>();
            List<String> binaryNames = new ArrayList<>();
            for (ITypeBinding parameter : method.getMethodDeclaration().getParameterTypes()) {
                parameters.add(parameter.getErasure().getQualifiedName());
                binaryNames.add(parameter.getErasure().getBinaryName());
            }
            member.put("parameterTypes", parameters);
            member.put("parameterBinaryNames", binaryNames);
            member.put("returnBinaryName", method.getMethodDeclaration().getReturnType().getErasure().getBinaryName());
            member.put("returnType", method.getMethodDeclaration().getReturnType().getErasure().getQualifiedName());
        }
        location.binaryMember = member;
        return location;
    }

    static RawLocation emptyLocation(ClassFileDesc desc) {
        RawLocation l = new RawLocation();
        l.classFile = desc;
        return l;
    }

    // ── Definition ────────────────────────────────────────────────────────

    static List<RawLocation> definition(Units units, int line, int character) {
        Unit u = units.target;
        if (u == null) {
            return List.of();
        }
        int offset = u.offset(line, character);
        IBinding element = elementAt(u, offset);
        RawLocation loc;
        if (element == null) {
            loc = breakContinue(u, offset);
        } else {
            loc = elementLocation(units, element, true);
        }
        return loc == null ? List.of() : List.of(loc);
    }

    private static RawLocation breakContinue(Unit u, int offset) {
        if (offset < 0) {
            return null;
        }
        ASTNode selected = NodeFinder.perform(u.cu, offset, 0);
        ASTNode node = null;
        SimpleName label = null;
        if (selected instanceof BreakStatement bs) {
            node = bs;
            label = bs.getLabel();
        } else if (selected instanceof ContinueStatement cs) {
            node = cs;
            label = cs.getLabel();
        } else if (selected instanceof SimpleName && selected.getParent() instanceof BreakStatement bs) {
            node = bs;
            label = bs.getLabel();
        } else if (selected instanceof SimpleName && selected.getParent() instanceof ContinueStatement cs) {
            node = cs;
            label = cs.getLabel();
        }
        if (node == null) {
            return null;
        }
        ASTNode parent = node.getParent();
        ASTNode target = null;
        while (parent != null) {
            if (parent instanceof MethodDeclaration || parent instanceof Initializer) {
                break;
            }
            if (label == null) {
                if (parent instanceof ForStatement || parent instanceof EnhancedForStatement || parent instanceof WhileStatement || parent instanceof DoStatement) {
                    target = parent;
                    break;
                }
                if (node instanceof BreakStatement && (parent instanceof SwitchStatement || parent instanceof SwitchExpression)) {
                    target = parent;
                    break;
                }
            } else if (parent instanceof LabeledStatement ls && ls.getLabel().getIdentifier().equals(label.getIdentifier())) {
                target = ls;
                break;
            }
            parent = parent.getParent();
        }
        if (target == null) {
            return null;
        }
        int start = target.getStartPosition();
        // TokenScanner.getNextEndOffset(node.getStartPosition(), true): end of the break/continue keyword.
        int end = keywordEnd(u.source, node.getStartPosition()) - start;
        if (start < 0 || end < 0) {
            return null;
        }
        return u.location(start, end);
    }

    private static int keywordEnd(String source, int pos) {
        int i = pos;
        while (i < source.length() && Character.isJavaIdentifierPart(source.charAt(i))) {
            i++;
        }
        return i;
    }

    // ── Type definition ───────────────────────────────────────────────────

    static List<RawLocation> typeDefinition(Units units, int line, int character) {
        Unit u = units.target;
        if (u == null) {
            return null;
        }
        int offset = u.offset(line, character);
        if (offset < 0) {
            return null;
        }
        ASTNode covering = new NodeFinder(u.cu, offset, 0).getCoveringNode();
        if (!(covering instanceof SimpleName name)) {
            return null;
        }
        IBinding b = name.resolveBinding();
        ITypeBinding type = null;
        if (b instanceof IVariableBinding v) {
            type = v.getType();
        } else if (b instanceof ITypeBinding t) {
            type = t;
        }
        if (type == null) {
            return null;
        }
        if (type.isArray()) {
            type = type.getElementType();
        }
        if (type.isPrimitive() || type.isNullType() || type.isRecovered()) {
            return null;
        }
        if (type.isCapture() || type.isWildcardType()) {
            type = type.getErasure();
        }
        RawLocation loc = elementLocation(units, type.isTypeVariable() ? type : type.getTypeDeclaration(), true);
        return loc == null ? null : List.of(loc);
    }

    // ── Declaration ───────────────────────────────────────────────────────

    static List<RawLocation> declaration(Units units, int line, int character) {
        Unit u = units.target;
        if (u == null) {
            return List.of();
        }
        IBinding element = elementAt(u, u.offset(line, character));
        if (!(element instanceof IMethodBinding method)) {
            return List.of();
        }
        IMethodBinding decl = findDeclaringMethod(method);
        if (decl == null) {
            return List.of();
        }
        RawLocation loc = elementLocation(units, decl.getMethodDeclaration(), true);
        return loc == null ? List.of() : List.of(loc);
    }

    /** {@code FindLinksHandler.findLinks("superImplementation", ...)}. */
    static List<RawLocation> superImplementation(Units units, int line, int character) {
        Unit u = units.target;
        if (u == null) {
            return List.of();
        }
        IBinding element = elementAt(u, u.offset(line, character));
        if (!(element instanceof IMethodBinding method) || method.isConstructor()
                || method.getDeclaringClass() == null || method.getDeclaringClass().isInterface()) {
            return List.of();
        }
        IMethodBinding overridden = findOverriddenMethod(method);
        if (overridden == null || overridden.getMethodDeclaration().isEqualTo(method.getMethodDeclaration())) {
            return List.of();
        }
        RawLocation loc = elementLocation(units, overridden.getMethodDeclaration(), true);
        if (loc == null) {
            return List.of();
        }
        ITypeBinding declaring = overridden.getDeclaringClass().getErasure();
        String typeName = declaring.getBinaryName() != null ? declaring.getBinaryName() : declaring.getQualifiedName();
        loc.displayName = typeName + "." + overridden.getName();
        return List.of(loc);
    }

    /** {@code MethodOverrideTester.findDeclaringMethod(method, false)}. */
    static IMethodBinding findDeclaringMethod(IMethodBinding method) {
        IMethodBinding result = null;
        IMethodBinding overridden = findOverriddenMethod(method);
        Set<String> seen = new LinkedHashSet<>();
        while (overridden != null && seen.add(overridden.getKey())) {
            result = overridden;
            overridden = findOverriddenMethod(result);
        }
        return result;
    }

    static IMethodBinding findOverriddenMethod(IMethodBinding overriding) {
        int mods = overriding.getModifiers();
        if (Modifier.isPrivate(mods) || Modifier.isStatic(mods) || overriding.isConstructor()) {
            return null;
        }
        ITypeBinding type = overriding.getDeclaringClass();
        if (type == null) {
            return null;
        }
        ITypeBinding superClass = type.getSuperclass();
        if (superClass != null) {
            IMethodBinding res = findOverriddenMethodInHierarchy(superClass, overriding);
            if (res != null) {
                return res;
            }
        }
        for (ITypeBinding intf : type.getInterfaces()) {
            IMethodBinding res = findOverriddenMethodInHierarchy(intf, overriding);
            if (res != null) {
                return res;
            }
        }
        return null;
    }

    static IMethodBinding findOverriddenMethodInHierarchy(ITypeBinding type, IMethodBinding overriding) {
        IMethodBinding method = findOverriddenMethodInType(type, overriding);
        if (method != null) {
            return method;
        }
        ITypeBinding superClass = type.getSuperclass();
        if (superClass != null) {
            IMethodBinding res = findOverriddenMethodInHierarchy(superClass, overriding);
            if (res != null) {
                return res;
            }
        }
        for (ITypeBinding intf : type.getInterfaces()) {
            IMethodBinding res = findOverriddenMethodInHierarchy(intf, overriding);
            if (res != null) {
                return res;
            }
        }
        return null;
    }

    /** A method of {@code type} that {@code overriding} overrides (or has the same signature as). */
    static IMethodBinding findOverriddenMethodInType(ITypeBinding type, IMethodBinding overriding) {
        for (IMethodBinding candidate : type.getDeclaredMethods()) {
            if (candidate.isConstructor() || !candidate.getName().equals(overriding.getName())) {
                continue;
            }
            int mods = candidate.getModifiers();
            if (Modifier.isPrivate(mods) || Modifier.isStatic(mods)) {
                continue;
            }
            if (overriding.overrides(candidate) || overriding.isSubsignature(candidate)
                    || candidate.getMethodDeclaration().getKey().equals(overriding.getMethodDeclaration().getKey())) {
                return candidate.getMethodDeclaration();
            }
        }
        return null;
    }

    // ── Implementations ───────────────────────────────────────────────────

    static final class TypeInfo {
        Unit unit;
        ASTNode decl;
        ITypeBinding binding;
    }

    static List<TypeInfo> sourceTypes(Units units) {
        List<TypeInfo> out = new ArrayList<>();
        for (Unit u : units.sourceUnits()) {
            u.cu.accept(new ASTVisitor() {
                private boolean add(ASTNode node, ITypeBinding b) {
                    if (b != null) {
                        TypeInfo t = new TypeInfo();
                        t.unit = u;
                        t.decl = node;
                        t.binding = b.getTypeDeclaration();
                        out.add(t);
                    }
                    return true;
                }

                @Override public boolean visit(TypeDeclaration node) { return add(node, node.resolveBinding()); }
                @Override public boolean visit(EnumDeclaration node) { return add(node, node.resolveBinding()); }
                @Override public boolean visit(RecordDeclaration node) { return add(node, node.resolveBinding()); }
                @Override public boolean visit(AnnotationTypeDeclaration node) { return add(node, node.resolveBinding()); }
                @Override public boolean visit(AnonymousClassDeclaration node) { return add(node, node.resolveBinding()); }
            });
        }
        return out;
    }

    static List<ITypeBinding> directSupertypes(ITypeBinding t) {
        List<ITypeBinding> out = new ArrayList<>();
        if (t.getSuperclass() != null) {
            out.add(t.getSuperclass().getTypeDeclaration());
        }
        for (ITypeBinding i : t.getInterfaces()) {
            out.add(i.getTypeDeclaration());
        }
        return out;
    }

    /** All (transitive) source subtypes of {@code type}, breadth first. */
    static List<TypeInfo> allSubtypes(List<TypeInfo> types, ITypeBinding type) {
        List<TypeInfo> out = new ArrayList<>();
        Set<String> seen = new LinkedHashSet<>();
        List<String> frontier = new ArrayList<>(List.of(type.getTypeDeclaration().getKey()));
        seen.add(frontier.get(0));
        while (!frontier.isEmpty()) {
            List<String> next = new ArrayList<>();
            for (String k : frontier) {
                for (TypeInfo ti : types) {
                    if (seen.contains(ti.binding.getKey())) {
                        continue;
                    }
                    for (ITypeBinding s : directSupertypes(ti.binding)) {
                        if (throughBinarySupertypes(s, k, new java.util.HashSet<>())) {
                            seen.add(ti.binding.getKey());
                            out.add(ti);
                            next.add(ti.binding.getKey());
                            break;
                        }
                    }
                }
            }
            frontier = next;
        }
        return out;
    }

    private static boolean throughBinarySupertypes(ITypeBinding type, String key, Set<String> seen) {
        if (type.getKey().equals(key)) return true;
        if (type.isFromSource() || !seen.add(type.getKey())) return false;
        for (ITypeBinding parent : directSupertypes(type)) {
            if (throughBinarySupertypes(parent, key, seen)) return true;
        }
        return false;
    }

    static Set<String> allSupertypeKeys(ITypeBinding t) {
        Set<String> out = new LinkedHashSet<>();
        List<ITypeBinding> work = new ArrayList<>(directSupertypes(t));
        while (!work.isEmpty()) {
            ITypeBinding s = work.remove(0);
            if (out.add(s.getKey())) {
                work.addAll(directSupertypes(s));
            }
        }
        return out;
    }

    static RawLocation typeLocation(TypeInfo ti) {
        ASTNode name = nameNode(ti.decl);
        return ti.unit.location(name.getStartPosition(), name.getLength());
    }

    static ITypeBinding parentType(ASTNode node) {
        ASTNode p = node.getParent();
        while (p != null) {
            if (p instanceof AbstractTypeDeclaration td) {
                return td.resolveBinding();
            }
            if (p instanceof AnonymousClassDeclaration acd) {
                return acd.resolveBinding();
            }
            p = p.getParent();
        }
        return null;
    }

    static List<RawLocation> implementations(Units units, int line, int character) {
        Unit u = units.target;
        if (u == null) {
            return List.of();
        }
        int offset = u.offset(line, character);
        IBinding element = elementAt(u, offset);
        if (!(element instanceof ITypeBinding t && !t.isTypeVariable() || element instanceof IMethodBinding)) {
            return List.of();
        }
        List<RawLocation> locations;
        if (element instanceof ITypeBinding type) {
            locations = new ArrayList<>();
            for (TypeInfo ti : allSubtypes(sourceTypes(units), type)) {
                locations.add(typeLocation(ti));
            }
        } else {
            List<RawLocation> found = methodImplementations(units, u, offset, (IMethodBinding) element);
            locations = found == null ? new ArrayList<>() : new ArrayList<>(found);
        }
        if (shouldIncludeDefinition(u, offset, element, locations)) {
            RawLocation def = elementLocation(units, element, true);
            if (def != null) {
                locations.add(0, def);
            }
        }
        return locations;
    }

    private static boolean isUnimplemented(IBinding element) {
        if (element instanceof IMethodBinding m) {
            return Modifier.isAbstract(m.getModifiers()) || m.getDeclaringClass() != null && m.getDeclaringClass().isInterface();
        }
        if (element instanceof ITypeBinding t) {
            return Modifier.isAbstract(t.getModifiers()) || t.isInterface();
        }
        return false;
    }

    private static boolean shouldIncludeDefinition(Unit u, int offset, IBinding element, List<RawLocation> implementations) {
        if (isUnimplemented(element) && !implementations.isEmpty()) {
            return false;
        }
        ASTNode node = NodeFinder.perform(u.cu, offset, 0);
        return node instanceof SimpleName && !(node.getParent() instanceof MethodDeclaration
                || node.getParent() instanceof SuperMethodInvocation || node.getParent() instanceof AbstractTypeDeclaration);
    }

    private static List<RawLocation> methodImplementations(Units units, Unit u, int offset, IMethodBinding method) {
        int mods = method.getModifiers();
        ITypeBinding declaring = method.getDeclaringClass();
        if (Modifier.isPrivate(mods) || Modifier.isFinal(mods) || Modifier.isStatic(mods) || method.isConstructor()
                || declaring != null && Modifier.isFinal(declaring.getModifiers())) {
            return null;
        }
        ASTNode node = NodeFinder.perform(u.cu, offset, 0);
        ITypeBinding parentTypeBinding = null;
        if (node instanceof SimpleName) {
            ASTNode parent = node.getParent();
            if (parent instanceof MethodInvocation mi) {
                Expression expression = mi.getExpression();
                parentTypeBinding = expression == null ? parentType(node) : expression.resolveTypeBinding();
            } else if (parent instanceof SuperMethodInvocation) {
                RawLocation l = elementLocation(units, method, false);
                return l == null ? List.of() : List.of(l);
            } else if (parent instanceof MethodDeclaration) {
                parentTypeBinding = parentType(node);
            }
        }
        if (parentTypeBinding != null && parentTypeBinding.isTypeVariable()) {
            ITypeBinding[] bounds = parentTypeBinding.getTypeBounds();
            parentTypeBinding = bounds.length > 0 ? bounds[0].getTypeDeclaration() : null;
        }
        if (parentTypeBinding == null) {
            return null;
        }
        ITypeBinding receiver = parentTypeBinding.getTypeDeclaration();
        List<TypeInfo> types = sourceTypes(units);
        Set<String> scope = new LinkedHashSet<>();
        if (receiver.isInterface()) {
            ITypeBinding focus = declaring.getTypeDeclaration();
            scope.add(focus.getKey());
            scope.addAll(allSupertypeKeys(focus));
            for (TypeInfo ti : allSubtypes(types, focus)) {
                scope.add(ti.binding.getKey());
            }
        } else if (findOverriddenMethodInType(receiver, method) == null) {
            scope.add(receiver.getKey());
            scope.addAll(allSupertypeKeys(receiver));
            for (TypeInfo ti : allSubtypes(types, receiver)) {
                scope.add(ti.binding.getKey());
            }
        } else {
            if (Modifier.isAbstract(method.getModifiers())) {
                scope.add(receiver.getKey());
            }
            for (TypeInfo ti : allSubtypes(types, receiver)) {
                scope.add(ti.binding.getKey());
            }
        }
        List<RawLocation> results = new ArrayList<>();
        for (TypeInfo ti : types) {
            if (!scope.contains(ti.binding.getKey())) {
                continue;
            }
            List<?> bodies = ti.decl instanceof AbstractTypeDeclaration td ? td.bodyDeclarations()
                    : ((AnonymousClassDeclaration) ti.decl).bodyDeclarations();
            for (Object o : bodies) {
                if (!(o instanceof MethodDeclaration md) || md.isConstructor()) {
                    continue;
                }
                IMethodBinding mb = md.resolveBinding();
                if (mb == null || !mb.getName().equals(method.getName()) || !matchesSignature(mb, method)) {
                    continue;
                }
                if (Modifier.isAbstract(mb.getModifiers())) {
                    continue;
                }
                results.add(ti.unit.location(md.getName().getStartPosition(), md.getName().getLength()));
            }
        }
        return results;
    }

    private static boolean matchesSignature(IMethodBinding candidate, IMethodBinding method) {
        return candidate.getMethodDeclaration().getKey().equals(method.getKey()) || candidate.overrides(method)
                || candidate.isSubsignature(method) || sameErasures(candidate, method);
    }

    // ── References ────────────────────────────────────────────────────────

    /**
     * The references of the element at a position. With {@code run} false only the
     * searches are named ({@code units.searched}: the element, then the accessors of a
     * field), without running them: the server asks for that first, because it answers
     * the search for a source method from the semantic index instead.
     */
    static List<RawLocation> references(Units units, int line, int character, boolean run) {
        Unit u = units.target;
        List<RawLocation> locations = new ArrayList<>();
        if (u == null) {
            return locations;
        }
        int offset = u.offset(line, character);
        IBinding element = elementAt(u, offset);
        if (element == null) {
            element = memberAt(u, offset);
        }
        if (element == null) {
            return locations;
        }
        Options o = units.options;
        units.selectedSignature = parameterizedSignature(u, offset, element);
        searchOrName(units, element, o.includeDeclaration, locations, run);
        if (o.includeAccessors && element instanceof IVariableBinding field && field.isField()) {
            ITypeBinding owner = field.getDeclaringClass();
            if (owner != null) {
                IMethodBinding getter = getter(field, owner);
                if (getter != null) {
                    searchOrName(units, getter, false, locations, run);
                }
                IMethodBinding setter = setter(field, owner);
                if (setter != null) {
                    searchOrName(units, setter, false, locations, run);
                }
                ITypeBinding builder = builderType(field, owner);
                if (builder != null) {
                    for (IMethodBinding m : builder.getDeclaredMethods()) {
                        ITypeBinding[] params = m.getParameterTypes();
                        if (params.length == 1 && m.getName().equals(field.getName())
                                && params[0].getErasure().getQualifiedName().equals(field.getType().getErasure().getQualifiedName())) {
                            searchOrName(units, m.getMethodDeclaration(), false, locations, run);
                        }
                    }
                }
            }
        }
        return locations;
    }

    /** The signature JDT's pattern takes type arguments from: that of a parameterized type selected by name. */
    private static String parameterizedSignature(Unit u, int offset, IBinding element) {
        if (!(element instanceof ITypeBinding) || !(NodeFinder.perform(u.cu, offset, 0) instanceof SimpleName name)) return null;
        ASTNode type = name.getParent();
        while (type instanceof Name) type = type.getParent();
        if (type instanceof SimpleType && type.getParent() instanceof ParameterizedType outer && outer.getType() == type) type = outer;
        ITypeBinding binding = type instanceof Type selected ? selected.resolveBinding() : null;
        if (binding == null || !binding.isParameterizedType() || !key(binding).equals(key(element))) return null;
        return new org.eclipse.jdt.core.BindingKey(binding.getKey()).toSignature();
    }

    private static void searchOrName(Units units, IBinding element, boolean includeDeclaration, List<RawLocation> out,
            boolean run) {
        if (run) {
            search(units, element, includeDeclaration, out);
            return;
        }
        String key = key(element);
        if (key != null) {
            units.searched.add(includeDeclaration + "|" + key);
        }
    }

    /** References of elements given by binding key (another project's search). */
    static List<RawLocation> referencesByKeys(Units units, List<String> searchKeys) {
        List<RawLocation> locations = new ArrayList<>();
        for (String sk : searchKeys) {
            int bar = sk.indexOf('|');
            boolean includeDeclaration = Boolean.parseBoolean(sk.substring(0, bar));
            IBinding b = units.keyBindings.get(sk.substring(bar + 1));
            if (b != null) {
                search(units, normalize(b), includeDeclaration, locations);
            }
        }
        return locations;
    }

    private static String capitalize(String s) {
        return s.isEmpty() ? s : Character.toUpperCase(s.charAt(0)) + s.substring(1);
    }

    /** {@code GetterSetterUtil.getGetter}. */
    static IMethodBinding getter(IVariableBinding field, ITypeBinding owner) {
        boolean bool = "boolean".equals(field.getType().getQualifiedName());
        String name = field.getName();
        List<String> names = new ArrayList<>();
        if (owner.isRecord() && !Modifier.isStatic(field.getModifiers())) names.add(name);
        if (bool) {
            names.add(name.startsWith("is") && name.length() > 2 && Character.isUpperCase(name.charAt(2)) ? name : "is" + capitalize(name));
        }
        names.add("get" + capitalize(name));
        for (String n : names) {
            for (IMethodBinding m : owner.getDeclaredMethods()) {
                if (m.getName().equals(n) && m.getParameterTypes().length == 0 && !m.isSyntheticRecordMethod()) {
                    return m.getMethodDeclaration();
                }
            }
            if (bool) {
                break;
            }
        }
        return null;
    }

    /** {@code GetterSetterUtil.getSetter}. */
    static IMethodBinding setter(IVariableBinding field, ITypeBinding owner) {
        String name = field.getName();
        boolean bool = "boolean".equals(field.getType().getQualifiedName());
        String base = bool && name.startsWith("is") && name.length() > 2 && Character.isUpperCase(name.charAt(2)) ? name.substring(2) : name;
        String n = "set" + capitalize(base);
        for (IMethodBinding m : owner.getDeclaredMethods()) {
            ITypeBinding[] p = m.getParameterTypes();
            if (m.getName().equals(n) && p.length == 1
                    && p[0].getErasure().getQualifiedName().equals(field.getType().getErasure().getQualifiedName())) {
                return m.getMethodDeclaration();
            }
        }
        return null;
    }

    /** {@code ReferencesHandler.getBuilderName}: {@code Owner.OwnerBuilder} or {@code @Builder(builderClassName)}. */
    static ITypeBinding builderType(IVariableBinding field, ITypeBinding owner) {
        String builderName = owner.getName() + "Builder";
        for (IAnnotationBinding a : owner.getAnnotations()) {
            String an = a.getAnnotationType() == null ? "" : a.getAnnotationType().getQualifiedName();
            if (an.equals("Builder") || an.equals("lombok.Builder") || an.endsWith(".Builder")) {
                for (IMemberValuePairBinding pair : a.getDeclaredMemberValuePairs()) {
                    if ("builderClassName".equals(pair.getName()) && pair.getValue() instanceof String s && !s.isEmpty()) {
                        builderName = s;
                    }
                }
            }
        }
        for (ITypeBinding member : owner.getDeclaredTypes()) {
            if (member.getName().equals(builderName)) {
                return member;
            }
        }
        return null;
    }

    /** {@code ReferencesHandler.search}: references (and optionally the declaration) of {@code element}. */
    static void search(Units units, IBinding element, boolean includeDeclaration, List<RawLocation> out) {
        search(units, element, includeDeclaration, out, null);
    }

    static void search(Units units, IBinding element, boolean includeDeclaration, List<RawLocation> out,
            java.util.function.BiConsumer<Unit, List<RawLocation>> binaryConsumer) {
        String key = key(element);
        if (key == null) {
            return;
        }
        units.searched.add(includeDeclaration + "|" + key);
        int searchIndex = units.searched.size() - 1;
        if (!(sourceDeclaration(units, element) != null && !sourceDeclaration(units, element).unit.isClassFile())) {
            units.searchedSourceOnly = false;
        }
        boolean local = element instanceof IVariableBinding v && !v.isField() || element instanceof ITypeBinding t && t.isTypeVariable();
        units.ensureCandidates(referenceIdentifiers(element));
        int sourceCandidateCount = 0;
        for (Unit u : units.sourceUnits()) {
            List<int[]> matches = matches(u, element, key, includeDeclaration);
            if (!matches.isEmpty()) sourceCandidateCount++;
            for (int[] m : matches) {
                RawLocation location = u.location(m[0], m[1]);
                location.searchIndex = searchIndex;
                out.add(location);
            }
        }
        if (local || !units.options.includeClassFiles) {
            return;
        }
        // Library class files (application libraries) referencing a binary element.
        long searchStarted = System.nanoTime();
        ITypeBinding cfType = classFileType(element);
        if (cfType == null || cfType.isFromSource() && !isFromClassFileUnit(units, cfType)) {
            return;
        }
        // Candidates grouped by their top-level class file (one source/decompiled unit each).
        Map<String, ClassFileDesc> tops = new java.util.LinkedHashMap<>();
        Map<String, ClassFileDesc> searchUnits = new HashMap<>();
        Map<String, List<ClassFileDesc>> candidatesByTop = new HashMap<>();
        ClassFileDesc home = classFileOf(units.options, topLevel(cfType));
        boolean insideJre = home == null || home.isJrt();
        boolean homeAdded = false;
        List<String> libraries = units.options.libraries != null ? units.options.libraries : new ArrayList<>(units.options.classpath);
        if (units.options.libraries == null && libraries.stream().noneMatch(RuntimeImage::isImage)) {
            libraries.add("jrt");
        }
        for (String lib : libraries) {
            if (units.options.skipLibraries.contains(lib) || lib.equals("jrt") && !insideJre) {
                continue;
            }
            units.scannedLibraries.add(lib);
            List<ClassFileDesc> candidates = lib.equals("jrt")
                    ? LibraryReferences.jrtCandidates(null, element, cfType, null, includeDeclaration)
                    : LibraryReferences.candidates(lib, element, cfType, null, includeDeclaration);
            // Where a candidate's source is takes reading its class file and those
            // around it, several times each: on the search's threads, which wait
            // for the candidates, a few hundred candidates at a time.
            List<java.util.function.Supplier<List<Object[]>>> lookups = new ArrayList<>();
            for (int start = 0; start < candidates.size(); start += CANDIDATE_RUN) {
                List<ClassFileDesc> run = candidates.subList(start, Math.min(candidates.size(), start + CANDIDATE_RUN));
                lookups.add(() -> {
                    List<Object[]> located = new ArrayList<>(run.size());
                    for (ClassFileDesc cf : run) {
                        located.add(new Object[] {topDesc(cf), ClassFileService.searchSourceFileName(cf)});
                    }
                    return located;
                });
            }
            java.util.Iterator<ClassFileDesc> candidate = candidates.iterator();
            for (List<Object[]> located : SearchBatches.inOrder(lookups)) for (Object[] place : located) {
                ClassFileDesc cf = candidate.next();
                ClassFileDesc top = (ClassFileDesc) place[0];
                String sourceName = (String) place[1];
                if (sourceName != null) {
                    String identity = cf.root + "|" + cf.module + "|" + cf.packageName + "|" + sourceName;
                    ClassFileDesc previous = searchUnits.putIfAbsent(identity, top);
                    if (previous != null) top = previous;
                }
                tops.putIfAbsent(top.key(), top);
                candidatesByTop.computeIfAbsent(top.key(), ignored -> new ArrayList<>()).add(cf);
            }
        }
        if (home != null) {
            ClassFileDesc top = topDesc(home);
            tops.putIfAbsent(top.key(), top);
            List<ClassFileDesc> candidates = candidatesByTop.computeIfAbsent(top.key(), ignored -> new ArrayList<>());
            homeAdded = candidates.stream().noneMatch(candidate -> candidate.key().equals(home.key()));
            if (homeAdded) candidates.add(home);
        }
        if (PerfTrace.ENABLED) PerfTrace.line("  search candidates took=" + (System.nanoTime() - searchStarted) / 1000 + " tops=" + tops.size());
        // A resolved DOM keeps its compiler's binding environment alive. Emit
        // matches before resolving the next batch so a JDK-wide search does
        // not retain every compiler and syntax tree at once.
        List<ClassFileDesc> orderedTops = new ArrayList<>(tops.values());
        Map<Integer, Map<String, Map<String, java.util.function.Supplier<org.eclipse.jdt.internal.compiler.env.ICompilationUnit>>>> compilerSources = new HashMap<>();
        int nativeBatchSize = org.eclipse.jdt.internal.core.search.matching.MatchLocator.MAX_AT_ONCE;
        int candidateIndex = sourceCandidateCount;
        // Whether each has a source attached is asked of the archives the same way.
        if (!orderedTops.isEmpty()) ClassFileService.hasAttachedSource(orderedTops.get(0), units.options.attachments);
        List<java.util.function.Supplier<boolean[]>> attachmentLookups = new ArrayList<>();
        for (int start = 0; start < orderedTops.size(); start += CANDIDATE_RUN) {
            List<ClassFileDesc> run = orderedTops.subList(start, Math.min(orderedTops.size(), start + CANDIDATE_RUN));
            Map<String, String> attachments = units.options.attachments;
            attachmentLookups.add(() -> {
                boolean[] attached = new boolean[run.size()];
                for (int i = 0; i < attached.length; i++) attached[i] = ClassFileService.hasAttachedSource(run.get(i), attachments);
                return attached;
            });
        }
        java.util.BitSet withSource = new java.util.BitSet(orderedTops.size());
        int topIndex = 0;
        for (boolean[] attached : SearchBatches.inOrder(attachmentLookups)) {
            for (boolean has : attached) withSource.set(topIndex++, has);
        }
        topIndex = 0;
        for (ClassFileDesc top : orderedTops) {
            var searchSources = compilerSources.computeIfAbsent(candidateIndex++ / nativeBatchSize,
                    ignored -> new LinkedHashMap<>());
            if (!withSource.get(topIndex++)) continue;
            String name = top.classFileName.substring(0, top.classFileName.length() - 6);
            String qualified = top.packageName.isEmpty() ? name : top.packageName + "." + name;
            searchSources.computeIfAbsent(top.module == null ? "" : top.module, ignored -> new LinkedHashMap<>())
                    .putIfAbsent(qualified, () -> {
                        String source = ClassFileService.contents(top, units.options.attachments);
                        return source == null ? null : InMemoryCompilationUnit.withFileName(top.key(), source,
                                ClassFileService.unitName(top)).withPackage(top.packageName)
                                .withModule(top.module == null || top.module.isEmpty() ? null : top.module);
                    });
        }
        final int batchSize = nativeBatchSize;
        // Each batch has a compiler of its own and reads nothing of the request's
        // units but the target: its sources are parsed, resolved and outlined on
        // other threads, a few batches ahead of this one, which searches the batches
        // and reports their matches in order (matching reads the bindings of the
        // searched element, which belong to this thread).
        final Options options = units.options;
        final Unit target = units.target;
        List<java.util.function.Supplier<PreparedBatch>> batches = new ArrayList<>();
        for (int start = 0; start < orderedTops.size();) {
            int nativeBatch = (start + sourceCandidateCount) / nativeBatchSize;
            int end = Math.min(Math.min(start + batchSize, orderedTops.size()),
                    (nativeBatch + 1) * nativeBatchSize - sourceCandidateCount);
            List<ClassFileDesc> batch = orderedTops.subList(start, end);
            var searchSources = compilerSources.get(nativeBatch);
            start = end;
            batches.add(() -> {
                List<ClassFileDesc> toParse = new ArrayList<>();
                Map<String, Unit> parsed = new HashMap<>();
                for (ClassFileDesc top : batch) {
                    if (target != null && target.isClassFile()
                            && topDesc(target.classFile).key().equals(top.key())) {
                        parsed.put(top.key(), target);
                    } else if (ClassFileService.hasAttachedSource(top, options.attachments)) {
                        toParse.add(top);
                    }
                }
                List<Map.Entry<String, List<Map<String, Object>>>> outlines = new ArrayList<>();
                for (Unit cu : parseClassFiles(toParse, options, searchSources)) {
                    parsed.put(cu.classFile.key(), cu);
                    if (ClassFileService.hasAttachedSource(cu.classFile, options.attachments)) {
                        ClassFileDesc desc = cu.classFile;
                        String identity = desc.root + "|" + desc.module + "|" + desc.packageName + "|" + desc.sourceFileName;
                        outlines.add(Map.entry(identity, attachedOutline(cu, desc, options)));
                    }
                }
                return new PreparedBatch(batch, parsed, outlines);
            });
        }
        if (PerfTrace.ENABLED) PerfTrace.line("  search batches start at=" + (System.nanoTime() - searchStarted) / 1000 + " batches=" + batches.size());
        long consumed = 0;
        Map<String, java.util.Optional<ClassFileDesc>> classFiles = new HashMap<>();
        // Class files without source: matched by their declared members.
        Map<String, Integer> memberSearches = new HashMap<>();
        List<java.util.function.Supplier<List<RawLocation>>> memberSearch = new ArrayList<>();
        BinaryMemberReferences binaryMembers = null;
        ClassFileDesc declaringFile = home == null ? null : classFileOf(options, cfType);
        for (int i = withSource.nextClearBit(0); options.includeDecompiled && i < orderedTops.size(); i = withSource.nextClearBit(i + 1)) {
            ClassFileDesc top = orderedTops.get(i);
            if (top.isJrt() && options.systemModules != null && !options.systemModules.contains(top.module)) continue;
            if (binaryMembers == null) {
                binaryMembers = new BinaryMemberReferences(element, cfType, declaringFile,
                        searchIndex == 0 ? units.selectedSignature : null, includeDeclaration, options);
            }
            List<ClassFileDesc> candidates = new ArrayList<>(candidatesByTop.get(top.key()));
            if (home != null && top.key().equals(topDesc(home).key())) {
                // The declaring type is a candidate for its declaration, and only if it
                // refers to the element for the references.
                if (homeAdded) candidates.remove(home);
                if (includeDeclaration && declaringFile != null
                        && candidates.stream().noneMatch(candidate -> candidate.key().equals(declaringFile.key()))) {
                    candidates.add(declaringFile);
                }
            }
            var search = binaryMembers.search(candidates);
            if (search == null) continue;
            memberSearches.put(top.key(), memberSearch.size());
            memberSearch.add(search);
        }
        java.util.Iterator<List<RawLocation>> memberLocations = SearchBatches.smallInOrder(memberSearch).iterator();
        if (PerfTrace.ENABLED) PerfTrace.line("  search members at="
                + (System.nanoTime() - searchStarted) / 1000 + " tops=" + memberSearch.size());
        for (PreparedBatch prepared : SearchBatches.inOrder(batches)) {
            long consumeStart = System.nanoTime();
            for (var outline : prepared.outlines()) {
                units.sourceOutlines.put(outline.getKey(), outline.getValue());
            }
            Map<String, Unit> parsed = prepared.parsed();
            for (ClassFileDesc top : prepared.batch()) {
                Unit cu = parsed.get(top.key());
                boolean attached = ClassFileService.hasAttachedSource(top, units.options.attachments);
                if (!attached) {
                    if (memberSearches.containsKey(top.key())) for (RawLocation l : memberLocations.next()) {
                        l.searchIndex = searchIndex;
                        out.add(l);
                    }
                    continue;
                }
                if (cu == null) continue;
                // JDT batches all indexed candidates before testing the search
                // scope. Non-observable modules still participate in the
                // compiler's source environment and affect binding recovery.
                if (top.isJrt() && units.options.systemModules != null
                        && !units.options.systemModules.contains(top.module)) continue;
                units.binarySourceTypes.put(binarySourceIdentity(ClassFileService.complete(top)),
                        binarySourceTypes(top, cu, candidatesByTop));
                List<RawLocation> binaryMatches = binaryLocations(cu, top, element, key, includeDeclaration,
                        options, classFiles);
                for (RawLocation l : binaryMatches) {
                    l.searchIndex = searchIndex;
                    out.add(l);
                }
                if (binaryConsumer != null && !binaryMatches.isEmpty()) binaryConsumer.accept(cu, binaryMatches);
            }
            consumed += System.nanoTime() - consumeStart;
        }
        if (PerfTrace.ENABLED) PerfTrace.line("  search done at=" + (System.nanoTime() - searchStarted) / 1000 + " consuming=" + consumed / 1000);
    }

    /** Candidates looked up per task while a search prepares its batches. */
    private static final int CANDIDATE_RUN = 256;

    /** The binary types of an attached source unit: the candidates of the search and the types the source declares. */
    private static Map<String, Object> binarySourceTypes(ClassFileDesc top, Unit cu,
            Map<String, List<ClassFileDesc>> candidatesByTop) {
        List<Map<String, Object>> candidates = new ArrayList<>();
        Map<String, Map<String, Object>> types = new LinkedHashMap<>();
        for (ClassFileDesc candidate : candidatesByTop.getOrDefault(top.key(), List.of())) {
            Map<String, Object> facts = binaryTypeFacts(candidate);
            candidates.add(facts);
            types.put(candidate.classFileName, facts);
        }
        cu.cu.accept(new ASTVisitor() {
            private boolean add(ITypeBinding binding) {
                if (binding != null && binding.getBinaryName() != null) {
                    ClassFileDesc desc = new ClassFileDesc();
                    desc.root = top.root; desc.module = top.module; desc.packageName = top.packageName;
                    String name = binding.getBinaryName();
                    desc.classFileName = name.substring(name.lastIndexOf('.') + 1) + ".class";
                    types.computeIfAbsent(desc.classFileName, ignored -> binaryTypeFacts(desc));
                }
                return true;
            }
            @Override public boolean visit(TypeDeclaration node) { return add(node.resolveBinding()); }
            @Override public boolean visit(EnumDeclaration node) { return add(node.resolveBinding()); }
            @Override public boolean visit(RecordDeclaration node) { return add(node.resolveBinding()); }
            @Override public boolean visit(AnnotationTypeDeclaration node) { return add(node.resolveBinding()); }
            @Override public boolean visit(AnonymousClassDeclaration node) { return add(node.resolveBinding()); }
        });
        return Map.of("candidates", candidates, "types", types,
                "sourceFileName", top.sourceFileName == null ? "" : top.sourceFileName);
    }

    /** The matches of {@code element} in the attached source of a class file, in document order (without their search index). */
    private static List<RawLocation> binaryLocations(Unit cu, ClassFileDesc top, IBinding element, String key,
            boolean includeDeclaration, Options options, Map<String, java.util.Optional<ClassFileDesc>> classFiles) {
        List<RawLocation> binaryMatches = new ArrayList<>();
        for (int[] m : matches(cu, element, key, includeDeclaration)) {
            RawLocation l = cu.location(m[0], m[1]);
            l.defaultConstructor = m.length > 2 && m[2] == 2;
            l.uri = null;
            // A match belongs to its enclosing binary type.
            l.classFile = enclosingClassFile(cu, top, m[0], classFiles);
            l.binarySourceIdentity = binarySourceIdentity(ClassFileService.complete(top));
            l.binaryRangeUnavailable = !java.util.Objects.equals(l.classFile.sourceFileName, ClassFileService.complete(top).sourceFileName)
                    && !ClassFileService.hasAttachedSource(l.classFile, options.attachments);
            binaryMatches.add(l);
        }
        return binaryMatches;
    }

    /** {@code JDTLS_OUTLINE_VERIFY=<file>}: compare every outline taken from a compiler tree with the parsed one. */
    private static final String OUTLINE_VERIFY = System.getenv("JDTLS_OUTLINE_VERIFY");

    /**
     * The type outline of the attached source of a class file a search resolved. Its
     * compiler has the tree the outline is read from; parsing the source again for
     * it was a fourteenth of a library search. Member outlines need that parse.
     *
     * <p>The two outlines differ in one thing. The source-element parser starts a
     * declaration at the first comment before it, the compiler's parser at its
     * Javadoc comment: a type's range may start later here, by comments that are not
     * its documentation. The server uses the ranges to find the type a match lies
     * in, and matches lie in code and in the documentation of a declaration, never
     * in those comments, so it finds the same type.
     */
    private static List<Map<String, Object>> attachedOutline(Unit cu, ClassFileDesc desc, Options options) {
        java.util.function.Supplier<List<Map<String, Object>>> parsed = () -> SourceOutlineService.types(cu.source,
                ClassFileService.unitName(desc), options.sourceLevel, options.includeMemberOutlines);
        if (options.includeMemberOutlines) return parsed.get();
        List<Map<String, Object>> outline;
        try {
            outline = SourceOutlineService.typesOf(cu.cu, cu.source);
        } catch (RuntimeException e) {
            outline = null;
        }
        if (outline == null) return parsed.get();
        if (OUTLINE_VERIFY != null) verifyOutline(desc, outline, parsed.get());
        return outline;
    }

    /** Shadow check: the two outlines are equal but for range starts, which are never earlier in the derived one. */
    private static void verifyOutline(ClassFileDesc desc, List<Map<String, Object>> derived, List<Map<String, Object>> parsed) {
        boolean alike = derived.size() == parsed.size();
        for (int i = 0; alike && i < derived.size(); i++) {
            Map<String, Object> mine = new LinkedHashMap<>(derived.get(i));
            Map<String, Object> theirs = new LinkedHashMap<>(parsed.get(i));
            SemanticIndexService.Rng here = (SemanticIndexService.Rng) mine.remove("range");
            SemanticIndexService.Rng there = (SemanticIndexService.Rng) theirs.remove("range");
            com.google.gson.Gson gson = new com.google.gson.Gson();
            alike = gson.toJson(mine).equals(gson.toJson(theirs)) && here != null && there != null
                    && here.el == there.el && here.ec == there.ec
                    && (here.sl > there.sl || here.sl == there.sl && here.sc >= there.sc);
        }
        com.google.gson.Gson gson = new com.google.gson.Gson();
        String line = alike ? "MATCH outline " + desc.binaryPath()
                : "MISMATCH outline " + desc.binaryPath() + "\n  derived=" + gson.toJson(derived) + "\n  parsed=" + gson.toJson(parsed);
        try {
            synchronized (NavigationDataService.class) {
                Files.writeString(Path.of(OUTLINE_VERIFY), line + "\n", java.nio.file.StandardOpenOption.CREATE,
                        java.nio.file.StandardOpenOption.APPEND);
            }
        } catch (IOException e) {
            // the comparison is lost, not the answer
        }
    }

    /** One batch of a library search, resolved: its class files, their units and the outlines of their sources. */
    private record PreparedBatch(List<ClassFileDesc> batch, Map<String, Unit> parsed,
            List<Map.Entry<String, List<Map<String, Object>>>> outlines) {}

    private static String binarySourceIdentity(ClassFileDesc desc) {
        return desc.root + "|" + desc.module + "|" + desc.packageName + "|" + desc.sourceFileName;
    }

    /** Raw class-file methods, with JDT signatures decoded into parameter type names. */
    private static Map<String, Object> binaryTypeFacts(ClassFileDesc desc) {
        Map<String, Object> facts = new LinkedHashMap<>();
        facts.put("classFile", ClassFileService.complete(desc));
        String modelName = desc.classFileName.substring(0, desc.classFileName.length() - 6);
        int separator = modelName.lastIndexOf('$');
        facts.put("modelName", separator < 0 ? modelName
                : org.eclipse.jdt.internal.core.util.Util.localTypeName(modelName, separator, modelName.length()));
        List<Map<String, Object>> methods = new ArrayList<>();
        List<String> fields = new ArrayList<>();
        byte[] bytes = ClassFileService.bytes(desc);
        try {
            if (bytes != null) {
                var reader = new org.eclipse.jdt.internal.compiler.classfmt.ClassFileReader(bytes, null);
                if (reader.getFields() != null) for (var field : reader.getFields()) fields.add(new String(field.getName()));
                facts.put("member", reader.isMember());
                facts.put("modifiers", reader.getModifiers());
                if (reader.getEnclosingTypeName() != null) facts.put("enclosing", new String(reader.getEnclosingTypeName()));
                if (reader.getMethods() != null) for (var method : reader.getMethods()) {
                    char[] signature = method.getGenericSignature();
                    if (signature == null) signature = method.getMethodDescriptor();
                    List<String> parameters = new ArrayList<>();
                    for (char[] parameter : org.eclipse.jdt.core.Signature.getParameterTypes(signature)) {
                        parameters.add(org.eclipse.jdt.core.Signature.toString(
                                org.eclipse.jdt.core.Signature.getTypeErasure(new String(parameter))).replace('/', '.'));
                    }
                    List<String> signatures = new ArrayList<>();
                    for (char[] parameter : org.eclipse.jdt.core.Signature.getParameterTypes(signature)) {
                        signatures.add(new String(org.eclipse.jdt.internal.core.search.matching.ClassFileMatchLocator.convertClassFileFormat(parameter)));
                    }
                    methods.add(Map.of("name", new String(method.getSelector()),
                            "constructor", method.isConstructor(), "parameters", parameters, "parameterSignatures", signatures,
                            "returnSignature", new String(org.eclipse.jdt.internal.core.search.matching.ClassFileMatchLocator.convertClassFileFormat(
                                    org.eclipse.jdt.core.Signature.getReturnType(signature)))));
                }
            }
        } catch (org.eclipse.jdt.internal.compiler.classfmt.ClassFormatException failure) {
            throw new IllegalStateException("cannot read class-file methods", failure);
        }
        facts.put("fields", fields);
        facts.put("methods", methods);
        return facts;
    }

    /** The class file of the innermost type enclosing {@code offset} in a class file's source. */
    /**
     * {@code known} keeps, for one search, which class files exist and their
     * completed descriptions: a search reports many matches per type, and asking
     * the library for each of them read the class file twice and parsed it once
     * per match.
     */
    private static ClassFileDesc enclosingClassFile(Unit cu, ClassFileDesc top, int offset,
            Map<String, java.util.Optional<ClassFileDesc>> known) {
        ASTNode node = NodeFinder.perform(cu.cu, offset, 0);
        while (node != null && !(node instanceof AbstractTypeDeclaration) && !(node instanceof AnonymousClassDeclaration)) {
            node = node.getParent();
        }
        ITypeBinding b = node instanceof AbstractTypeDeclaration td ? td.resolveBinding()
                : node instanceof AnonymousClassDeclaration acd ? acd.resolveBinding() : null;
        String binary = b == null ? null : b.getBinaryName();
        if (binary != null) {
            ClassFileDesc d = new ClassFileDesc();
            d.root = top.root;
            d.module = top.module;
            d.packageName = top.packageName;
            d.classFileName = binary.substring(binary.lastIndexOf('.') + 1) + ".class";
            java.util.Optional<ClassFileDesc> existing = known.computeIfAbsent(d.key(), key -> {
                byte[] bytes = ClassFileService.bytes(d);
                if (bytes == null) return java.util.Optional.empty();
                d.sourceFileName = ClassFileService.sourceFileName(bytes);
                return java.util.Optional.of(d);
            });
            if (existing.isPresent()) return existing.get();
        }
        return ClassFileService.complete(top);
    }

    /** Resolve the contents of several class files in one batch. */
    static List<Unit> parseClassFiles(List<ClassFileDesc> descs, Options options) {
        return parseClassFiles(descs, options, Map.of());
    }

    private static List<Unit> parseClassFiles(List<ClassFileDesc> descs, Options options,
            Map<String, Map<String, java.util.function.Supplier<org.eclipse.jdt.internal.compiler.env.ICompilationUnit>>> sources) {
        List<Unit> out = new ArrayList<>();
        if (descs.isEmpty()) {
            return out;
        }
        // Resolve an attached-source search's complete native batch together:
        // all candidate declarations must exist before resolving lambda bodies.
        final int batchSize = sources.isEmpty() ? 64
                : org.eclipse.jdt.internal.core.search.matching.MatchLocator.MAX_AT_ONCE;
        if (descs.size() > batchSize) {
            for (int start = 0; start < descs.size(); start += batchSize) {
                out.addAll(parseClassFiles(descs.subList(start,
                        Math.min(start + batchSize, descs.size())), options, sources));
            }
            return out;
        }
        try {
            return resolveClassFiles(descs, options, sources);
        } catch (RuntimeException crash) {
            // jdt.ls resolves only the method bodies with a possible match; whole
            // units also reach expressions the compiler crashes on. Such a unit must
            // not cost the others their results: retry in halves, and the unit
            // itself against the class files of the other candidates.
            if (descs.size() > 1) {
                int middle = descs.size() / 2;
                out.addAll(parseClassFiles(descs.subList(0, middle), options, sources));
                out.addAll(parseClassFiles(descs.subList(middle, descs.size()), options, sources));
                return out;
            }
            if (!sources.isEmpty()) return parseClassFiles(descs, options, Map.of());
            java.util.logging.Logger.getLogger(NavigationDataService.class.getName()).log(
                    java.util.logging.Level.WARNING, "Cannot resolve " + descs.get(0).key(), crash);
            return out;
        }
    }

    private static List<Unit> resolveClassFiles(List<ClassFileDesc> descs, Options options,
            Map<String, Map<String, java.util.function.Supplier<org.eclipse.jdt.internal.compiler.env.ICompilationUnit>>> sources) {
        List<Unit> out = new ArrayList<>();
        Path tmp = null;
        try {
            tmp = Files.createTempDirectory("jdtls-cf");
            List<String> paths = new ArrayList<>();
            Map<String, Unit> byPath = new java.util.HashMap<>();
            int i = 0;
            for (ClassFileDesc d : descs) {
                String contents = ClassFileService.contents(d, options.attachments);
                if (contents == null || contents.isBlank()) {
                    continue;
                }
                Unit u = new Unit();
                u.classFile = ClassFileService.complete(d);
                u.source = contents;
                Path p = tmp.resolve(Integer.toString(i++) + ClassFileService.unitName(d));
                Files.createDirectories(p.getParent());
                Files.writeString(p, contents, StandardCharsets.UTF_8);
                paths.add(p.toString());
                byPath.put(p.toString(), u);
            }
            if (paths.isEmpty()) {
                return out;
            }
            ASTParser parser = newParser(options);
            Map<String, String> compilerOptions = BridgeOptions.map(options.sourceLevel);
            if (options.searchClasspath != null) BridgeOptions.configureEnvironment(parser,
                    options.searchClasspath.toArray(new String[0]));
            compilerOptions.put("org.eclipse.jdt.core.compiler.ignoreUnnamedModuleForSplitPackage", "enabled");
            // Nobody reads the tasks of a searched library source; looking for their
            // tags scans every comment a second time.
            compilerOptions.put(org.eclipse.jdt.internal.compiler.impl.CompilerOptions.OPTION_TaskTags, "");
            compilerOptions.put(org.eclipse.jdt.internal.compiler.impl.CompilerOptions.OPTION_TaskPriorities, "");
            parser.setCompilerOptions(compilerOptions);
            Map<String, String> modules = new HashMap<>();
            for (Map.Entry<String, Unit> entry : byPath.entrySet()) {
                if (entry.getValue().classFile.module != null) {
                    modules.put(entry.getKey(), entry.getValue().classFile.module);
                }
            }
            AstBindingsService.inModules(parser, modules, sources);
            String[] encodings = new String[paths.size()];
            Arrays.fill(encodings, "UTF-8");
            parser.createASTs(paths.toArray(new String[0]), encodings, new String[0], new FileASTRequestor() {
                @Override
                public void acceptAST(String sourceFilePath, CompilationUnit ast) {
                    Unit u = byPath.get(sourceFilePath);
                    if (u != null) {
                        u.cu = ast;
                        u.lineStarts = lineStarts(u.source);
                        out.add(u);
                    }
                }
            }, null);
        } catch (IOException e) {
            throw new RuntimeException(e);
        } finally {
            if (tmp != null) {
                deleteRecursively(tmp);
            }
        }
        return out;
    }

    private static ClassFileDesc topDesc(ClassFileDesc cf) {
        String top = ClassFileService.topLevelBinaryName(cf);
        ClassFileDesc d = new ClassFileDesc();
        d.root = cf.root;
        d.module = cf.module;
        d.packageName = cf.packageName;
        d.classFileName = top.substring(top.lastIndexOf('.') + 1) + ".class";
        ClassFileDesc completed = ClassFileService.complete(cf);
        if (completed.sourceFileName != null && completed.sourceFileName.endsWith(".java")) {
            String sourceClass = completed.sourceFileName.substring(0, completed.sourceFileName.length() - 5) + ".class";
            ClassFileDesc sourceUnit = new ClassFileDesc();
            sourceUnit.root = d.root; sourceUnit.module = d.module; sourceUnit.packageName = d.packageName;
            sourceUnit.classFileName = sourceClass;
            if (ClassFileService.bytes(sourceUnit) != null) d.classFileName = sourceClass;
        }
        return d;
    }

    /** Virtual-method receiver facts used by MethodLocator's super-invocation matching. */
    private static boolean superMethodReference(IBinding selected, IBinding occurrence, SimpleName name) {
        if (isDeclarationName(name) || !(selected instanceof IMethodBinding target) || target.isConstructor()
                || !(occurrence instanceof IMethodBinding method) || method.isConstructor()
                || !target.getName().equals(method.getName()) || !sameErasures(target, method)
                || Modifier.isStatic(target.getModifiers()) || Modifier.isPrivate(target.getModifiers())) return false;
        ITypeBinding receiver = method.getDeclaringClass();
        ASTNode parent = name.getParent();
        if (parent instanceof MethodInvocation invocation && invocation.getExpression() != null) {
            receiver = invocation.getExpression().resolveTypeBinding();
        } else if (parent instanceof MethodInvocation invocation
                && CompilerAstFacts.node(invocation) instanceof org.eclipse.jdt.internal.compiler.ast.MessageSend send) {
            receiver = CompilerAstFacts.type(invocation, send.actualReceiverType);
        } else if (parent instanceof ExpressionMethodReference reference) {
            receiver = reference.getExpression().resolveTypeBinding();
        } else if (parent instanceof TypeMethodReference reference) {
            receiver = reference.getType().resolveBinding();
        } else if (parent instanceof MethodRef reference && reference.getQualifier() != null) {
            if (CompilerAstFacts.node(reference) instanceof org.eclipse.jdt.internal.compiler.ast.MessageSend send
                    && send.isSuperAccess()) return false;
            receiver = reference.getQualifier().resolveTypeBinding();
        } else if (parent instanceof SuperMethodInvocation || parent instanceof SuperMethodReference
                || parent instanceof MethodRef) return false;
        ITypeBinding owner = target.getDeclaringClass();
        if (owner == null || receiver == null || method.getDeclaringClass() == null) return false;
        // Each parsed batch has its own lookup environment. DOM binding
        // object identity and isSubTypeCompatible cannot cross that boundary.
        Set<String> supertypes = allSupertypeKeys(owner.getTypeDeclaration());
        boolean receiverMatches = supertypes.contains(key(receiver));
        if (!receiverMatches && receiver.isInterface()) {
            receiverMatches = allSupertypeKeys(receiver).stream().anyMatch(supertypes::contains);
        }
        return receiverMatches && supertypes.contains(key(method.getDeclaringClass()));
    }

    static boolean isDeclarationName(SimpleName n) {
        StructuralPropertyDescriptor loc = n.getLocationInParent();
        return loc == TypeDeclaration.NAME_PROPERTY || loc == EnumDeclaration.NAME_PROPERTY || loc == AnnotationTypeDeclaration.NAME_PROPERTY
                || loc == RecordDeclaration.NAME_PROPERTY || loc == MethodDeclaration.NAME_PROPERTY
                || loc == VariableDeclarationFragment.NAME_PROPERTY || loc == SingleVariableDeclaration.NAME_PROPERTY
                || loc == EnumConstantDeclaration.NAME_PROPERTY || loc == TypeParameter.NAME_PROPERTY
                || loc == AnnotationTypeMemberDeclaration.NAME_PROPERTY;
    }

    private static org.eclipse.jdt.internal.core.search.matching.ConstructorLocator constructorLocator(
            IMethodBinding method, boolean declarations) {
        ITypeBinding owner = method.getDeclaringClass().getTypeDeclaration();
        String qualified = owner.getQualifiedName();
        String simple = owner.getName();
        String qualification = qualified.substring(0, Math.max(0, qualified.length() - simple.length()));
        if (qualification.endsWith(".")) qualification = qualification.substring(0, qualification.length() - 1);
        ITypeBinding[] parameters = method.getParameterTypes();
        char[][] qualifications = new char[parameters.length][];
        char[][] names = new char[parameters.length][];
        for (int i = 0; i < parameters.length; i++) {
            String name = parameters[i].getErasure().getQualifiedName();
            int separator = name.lastIndexOf('.');
            qualifications[i] = (separator < 0 ? "" : name.substring(0, separator)).toCharArray();
            names[i] = name.substring(separator + 1).toCharArray();
        }
        var pattern = new org.eclipse.jdt.internal.core.search.matching.ConstructorPattern(
                simple.toCharArray(), qualification.toCharArray(), qualifications, names,
                declarations ? org.eclipse.jdt.core.search.IJavaSearchConstants.ALL_OCCURRENCES
                        : org.eclipse.jdt.core.search.IJavaSearchConstants.REFERENCES,
                org.eclipse.jdt.core.search.SearchPattern.R_EXACT_MATCH
                        | org.eclipse.jdt.core.search.SearchPattern.R_CASE_SENSITIVE, method.isVarargs());
        return new org.eclipse.jdt.internal.core.search.matching.ConstructorLocator(pattern);
    }

    /** Offsets/lengths of the matches of {@code element} in {@code u}, in document order. */
    static List<int[]> matches(Unit u, IBinding element, String key, boolean includeDeclaration) {
        List<int[]> out = new ArrayList<>();
        boolean isType = element instanceof ITypeBinding t && !t.isTypeVariable();
        boolean isCtor = element instanceof IMethodBinding m && m.isConstructor();
        var constructorLocator = isCtor ? constructorLocator((IMethodBinding) element, includeDeclaration) : null;
        // A name that refers to the element spells its name (a type, a member or a
        // variable has no other spelling in source: `var` is excluded below and a
        // package is named by its last segment only). Most names of a unit do not,
        // and resolving the binding of each of them was most of a library search.
        String spelled = element instanceof ITypeBinding type
                ? type.isTypeVariable() ? type.getName()
                        : type.isArray() || type.isWildcardType() || type.isCapture() || type.isIntersectionType() ? null
                        : type.getErasure().getTypeDeclaration().getName()
                : element instanceof IMethodBinding || element instanceof IVariableBinding ? element.getName() : null;
        String expected = spelled == null || spelled.isEmpty() ? null : spelled;
        u.cu.accept(new ASTVisitor(true) {
            @Override
            public boolean visit(SimpleName node) {
                if (expected != null && !expected.equals(node.getIdentifier())) return false;
                IBinding b = node.resolveBinding();
                if (isType && b == null) b = CompilerAstFacts.typeName(node);
                if (b == null) {
                    return false;
                }
                if (b instanceof IPackageBinding && !(element instanceof IPackageBinding)) {
                    return false;
                }
                if (element instanceof IVariableBinding field && field.isField()
                        && b instanceof IMethodBinding accessor && accessor.isSyntheticRecordMethod()
                        && accessor.getParameterTypes().length == 0
                        && field.getName().equals(accessor.getName())
                        && field.getDeclaringClass() != null && accessor.getDeclaringClass() != null
                        && key(field.getDeclaringClass()).equals(key(accessor.getDeclaringClass()))) {
                    b = field;
                }
                if (!key.equals(key(b)) && !superMethodReference(element, b, node)) {
                    return false;
                }
                // MethodLocator returns an inaccurate level for an invocation
                // whose compiler result type remains unresolved, even if
                // recovery exposes a method binding through the DOM.
                if (element instanceof IMethodBinding && node.getParent() instanceof MethodInvocation invocation
                        && CompilerAstFacts.node(invocation) instanceof org.eclipse.jdt.internal.compiler.ast.Expression expression
                        && expression.resolvedType == null) return false;
                boolean decl = isDeclarationName(node);
                if (isType && node.getParent() instanceof SimpleType type && type.isVar()) return false;
                if (decl && !includeDeclaration) {
                    return false;
                }
                ASTNode range = node;
                if (isType && node.getParent() instanceof QualifiedName qn && qn.getName() == node
                        && (qn.getQualifier().resolveBinding() instanceof IPackageBinding
                            || CompilerAstFacts.typeName(qn) != null)) {
                    range = qn;
                }
                int start = range.getStartPosition();
                int end = start + range.getLength();
                // MethodReferenceMatch spans the selector through the argument list.
                if (node.getParent() instanceof MethodInvocation mi && mi.getName() == node
                        || node.getParent() instanceof SuperMethodInvocation smi && smi.getName() == node) {
                    ASTNode inv = node.getParent();
                    end = inv.getStartPosition() + inv.getLength();
                    if (CompilerAstFacts.node(inv) instanceof org.eclipse.jdt.internal.compiler.ast.MessageSend send) {
                        end = send.sourceEnd + 1;
                    }
                    // ASTConverter removes parentheses from the ECJ node's
                    // range in place. The enclosing DOM nodes retain the
                    // original sourceEnd used by MethodLocator.
                    while (inv.getParent() instanceof ParenthesizedExpression parentheses) {
                        inv = parentheses;
                        end = inv.getStartPosition() + inv.getLength();
                    }
                }
                if (node.getParent() instanceof MethodRef ref && ref.getName() == node) {
                    end = ref.getStartPosition() + ref.getLength();
                }
                out.add(new int[] { start, end - start });
                return false;
            }

            @Override
            public boolean visit(ClassInstanceCreation node) {
                if (isCtor) {
                    // DOM recovery can expose Object's constructor for an
                    // allocation whose actual type is absent from the search
                    // compiler's runtime. It is not an accurate compiler match.
                    if (CompilerAstFacts.node(node) instanceof org.eclipse.jdt.internal.compiler.ast.AllocationExpression allocation
                            && (allocation.binding == null || !allocation.binding.isValidBinding()
                                    || allocation.resolvedType == null
                                    || (allocation.resolvedType.tagBits & org.eclipse.jdt.internal.compiler.lookup.TagBits.HasMissingType) != 0)) return true;
                    IMethodBinding c = selectedConstructor(node);
                    if (c != null && key.equals(key(c))) {
                        int start = node.getAnonymousClassDeclaration() == null ? node.getStartPosition()
                                : node.getType().getStartPosition();
                        int end = node.getStartPosition() + node.getLength();
                        if (node.getAnonymousClassDeclaration() != null) {
                            end = node.getAnonymousClassDeclaration().getStartPosition();
                            while (end > start && Character.isWhitespace(u.source.charAt(end - 1))) end--;
                        }
                        out.add(new int[] { start, end - start });
                    }
                    // An anonymous implementation of an interface invokes
                    // Object's constructor, rather than an interface method.
                    if (node.getAnonymousClassDeclaration() != null
                            && node.getType().resolveBinding() != null && node.getType().resolveBinding().isInterface()
                            && implicitSuper(node.getAnonymousClassDeclaration().resolveBinding())) {
                        int start = node.getType().getStartPosition();
                        int end = node.getAnonymousClassDeclaration().getStartPosition();
                        while (end > start && Character.isWhitespace(u.source.charAt(end - 1))) end--;
                        out.add(new int[] { start, end - start });
                    }
                }
                return true;
            }

            boolean implicitSuper(ITypeBinding type) {
                if (!isCtor || type == null || type.getSuperclass() == null) return false;
                for (IMethodBinding constructor : type.getSuperclass().getDeclaredMethods()) {
                    if (constructor.isConstructor() && constructor.getParameterTypes().length == 0
                            && key.equals(key(constructor))) return true;
                }
                return false;
            }

            @Override public boolean visit(TypeDeclaration node) {
                if (constructorLocator != null && CompilerAstFacts.node(node)
                        instanceof org.eclipse.jdt.internal.compiler.ast.TypeDeclaration declaration
                        && constructorLocator.resolveLevel(declaration) == 3) {
                    out.add(new int[] { node.getName().getStartPosition(), node.getName().getLength(), 2 });
                }
                return true;
            }

            @Override public boolean visit(MethodDeclaration node) {
                if (constructorLocator != null && node.isConstructor()
                        // The declaration name visitor already reports this
                        // constructor itself. This branch reports its implicit
                        // super-constructor reference, which can share the range.
                        && !key.equals(key(node.resolveBinding()))
                        && CompilerAstFacts.node(node) instanceof org.eclipse.jdt.internal.compiler.ast.ConstructorDeclaration declaration
                        && declaration.constructorCall != null
                        && declaration.constructorCall.accessMode == org.eclipse.jdt.internal.compiler.ast.ExplicitConstructorCall.ImplicitSuper
                        && constructorLocator.resolveLevel(declaration) == 3) {
                    out.add(new int[] { node.getName().getStartPosition(), node.getName().getLength() });
                }
                return true;
            }

            @Override
            public boolean visit(SuperConstructorInvocation node) {
                if (constructorLocator != null && CompilerAstFacts.node(node)
                        instanceof org.eclipse.jdt.internal.compiler.ast.ExplicitConstructorCall call
                        && constructorLocator.match(call, new org.eclipse.jdt.internal.core.search.matching.MatchingNodeSet(true)) != 0
                        && constructorLocator.resolveLevel(call) == 3) {
                    out.add(new int[] { node.getStartPosition(), node.getLength() });
                }
                return true;
            }

            @Override
            public boolean visit(ConstructorInvocation node) {
                if (constructorLocator != null && CompilerAstFacts.node(node)
                        instanceof org.eclipse.jdt.internal.compiler.ast.ExplicitConstructorCall call
                        && constructorLocator.match(call, new org.eclipse.jdt.internal.core.search.matching.MatchingNodeSet(true)) != 0
                        && constructorLocator.resolveLevel(call) == 3) {
                    out.add(new int[] { node.getStartPosition(), node.getLength() });
                }
                return true;
            }
        });
        if (isType) {
            Set<Long> ranges = new java.util.HashSet<>();
            for (int[] range : out) ranges.add(((long) range[0] << 32) | (range[1] & 0xffffffffL));
            for (var reference : CompilerAstFacts.javadocTypes(u.cu)) {
                var binding = reference.resolvedType;
                if (binding instanceof org.eclipse.jdt.internal.compiler.lookup.ArrayBinding array) binding = array.leafComponentType;
                if (binding == null || !binding.isValidBinding() || !key.equals(key(CompilerAstFacts.type(u.cu, binding)))) continue;
                int start = reference.sourceStart;
                int length = reference.sourceEnd - start + 1;
                if (ranges.add(((long) start << 32) | (length & 0xffffffffL))) out.add(new int[] { start, length });
            }
        }
        out.sort(Comparator.comparingInt(a -> a[0]));
        return out;
    }

    // ── Class file lookup (ClassFileUtil.getURI) ──────────────────────────

    static ClassFileInfoResponse classFileInfo(long id, Map<String, String> files, Options options, String fqn) {
        String search = fqn;
        String inner = null;
        int dollar = fqn.indexOf('$');
        if (dollar > 0) {
            search = fqn.substring(0, dollar);
            inner = fqn.substring(dollar + 1);
        }
        // Source types first.
        if (files != null) {
            List<String> uris = new ArrayList<>(files.keySet());
            Collections.sort(uris);
            for (String uri : uris) {
                String src = files.get(uri);
                if (src == null || !looksLikeJava(uri)) {
                    continue;
                }
                ASTParser p = ASTParser.newParser(AST.getJLSLatest());
                p.setKind(ASTParser.K_COMPILATION_UNIT);
                p.setSource(src.toCharArray());
                p.setCompilerOptions(BridgeOptions.map(options.sourceLevel));
                CompilationUnit cu = (CompilationUnit) p.createAST(null);
                String pkg = cu.getPackage() == null ? "" : cu.getPackage().getName().getFullyQualifiedName();
                for (Object t : cu.types()) {
                    AbstractTypeDeclaration td = (AbstractTypeDeclaration) t;
                    String name = pkg.isEmpty() ? td.getName().getIdentifier() : pkg + "." + td.getName().getIdentifier();
                    if (name.equalsIgnoreCase(search)) {
                        if (inner == null || hasMember(td, inner.split("\\$"), 0)) {
                            return new ClassFileInfoResponse(id, null, uri);
                        }
                    }
                }
            }
        }
        ClassFileDesc d = ClassFileService.locateIgnoreCase(options.classpath, fqn);
        if (d == null && inner != null) {
            return new ClassFileInfoResponse(id, null, null);
        }
        return new ClassFileInfoResponse(id, d, null);
    }

    private static boolean hasMember(AbstractTypeDeclaration td, String[] parts, int i) {
        if (i >= parts.length) {
            return true;
        }
        for (Object o : td.bodyDeclarations()) {
            if (o instanceof AbstractTypeDeclaration m && m.getName().getIdentifier().equals(parts[i])) {
                return hasMember(m, parts, i + 1);
            }
        }
        return false;
    }

    static Options options(BridgeProtocol.Request req) {
        Options o = new Options();
        o.classpath = req.classpath == null ? List.of() : req.classpath;
        o.searchClasspath = req.searchClasspath;
        o.sourceLevel = req.sourceLevel == null ? "21" : req.sourceLevel;
        o.includeClassFiles = req.includeClassFiles;
        o.includeDecompiled = req.includeDecompiled == null || req.includeDecompiled;
        o.includeDeclaration = req.includeDeclaration;
        o.includeAccessors = req.includeAccessors == null || req.includeAccessors;
        o.attachments = req.sourceAttachments == null ? Map.of() : req.sourceAttachments;
        o.libraries = req.libraries;
        o.skipLibraries = req.skipLibraries == null ? Set.of() : new java.util.HashSet<>(req.skipLibraries);
        o.systemModules = req.systemModules == null ? null : new java.util.HashSet<>(req.systemModules);
        return o;
    }

    /** Entry point for {@code navData}. */
    static Object navData(BridgeProtocol.Request req) {
        Options o = options(req);
        ClassFileDesc cf = ClassFileService.complete(req.classFile);
        String op = req.op == null ? "" : req.op;
        Map<String, String> files = req.files;
        if (cf != null && (op.equals("definition") || op.equals("typeDefinition") || op.equals("declaration") || op.equals("superImplementation") || op.equals("highlight"))) {
            // A class file only references library types.
            files = Map.of();
        }
        if (cf != null && op.equals("highlight") && !ClassFileService.hasAttachedSource(cf, o.attachments)) {
            return new NavDataResponse(req.id, List.of(), false);
        }
        List<String> keys = new ArrayList<>();
        if (req.searchKeys != null) {
            for (String sk : req.searchKeys) {
                keys.add(sk.substring(sk.indexOf('|') + 1));
            }
        }
        if (cf == null && targetedEligible(req, op, files, keys)) {
            Object result = navigateTargeted(req, o, op, files, keys);
            if (result != null) {
                return result;
            }
        }
        if (cf == null) {
            var entry = SNAPSHOTS.entry(files == null ? Map.of() : files, o.classpath,
                    BridgeOptions.shared(o.sourceLevel), keys);
            if (entry != null) {
                synchronized (entry) {
                    Map<String, String> sourceFiles = files;
                    Units snapshot = entry.get(() -> parse(sourceFiles, o, null, null, keys));
                    return navigate(req, o, cf, op, files, requestUnits(snapshot, o, req.uri));
                }
            }
        }
        return navigate(req, o, cf, op, files, parse(files, o, req.uri, cf, keys));
    }

    /**
     * Resolve the units a compile request checks, in the store that navigation and
     * hover read. The server compiles a file after every edit to report its
     * problems, and the requests that follow the edit ask about that file: with its
     * DOM resolved meanwhile, the first of them does not wait for it.
     */
    static void prime(BridgeProtocol.Request req) {
        Map<String, String> files = req.files;
        if (DISABLE_TARGETED || ResolvedUnits.DISABLED || !(files instanceof SourceSet) || req.uris == null) {
            return;
        }
        for (String uri : files.keySet()) {
            if (uri.endsWith("/module-info.java")) {
                return;
            }
        }
        Options o = options(req);
        var entry = TARGETED.entry(files, o.classpath, BridgeOptions.shared(o.sourceLevel), List.of());
        if (entry == null) {
            return;
        }
        synchronized (entry.lock()) {
            TargetedSnapshot snapshot = entry.get(() -> new TargetedSnapshot(files, o, entry.environment()));
            snapshot.activate();
            for (String uri : req.uris) {
                if (uri.endsWith(".java") && files.containsKey(uri)) {
                    ResolvedUnits.Resolved resolved = snapshot.store.resolveQuietly(uri);
                    // Also what every request about the unit asks first.
                    if (resolved != null) snapshot.store.namesConcealed(resolved);
                }
            }
        }
    }

    /** The answer from targeted resolution, or null when a batch must answer instead. */
    private static Object navigateTargeted(BridgeProtocol.Request req, Options o, String op,
            Map<String, String> files, List<String> keys) {
        var entry = TARGETED.entry(files, o.classpath, BridgeOptions.shared(o.sourceLevel), List.of());
        if (entry == null) {
            return navigateTargeted(req, o, op, files, keys, new TargetedSnapshot(files, o, null));
        }
        synchronized (entry.lock()) {
            TargetedSnapshot snapshot = entry.get(() -> new TargetedSnapshot(files, o, entry.environment()));
            snapshot.activate();
            return navigateTargeted(req, o, op, files, keys, snapshot);
        }
    }

    private static Object navigateTargeted(BridgeProtocol.Request req, Options o, String op,
            Map<String, String> files, List<String> keys, TargetedSnapshot snapshot) {
        Units targeted = snapshot.units(o, req.uri);
        if (targeted == null || targeted.fullParseRequired) {
            return null;
        }
        Object result = navigate(req, o, null, op, files, targeted);
        if (targeted.fullParseRequired) {
            return null;
        }
        if (VERIFY_TARGETED) {
            verifyTargeted(req, o, op, files, keys, result);
        }
        return result;
    }

    /**
     * Shadow check: {@code JDTLS_NAV_VERIFY=<file>} compares every targeted answer with
     * the batch answer and appends the outcome to the file. Only the compiler flag bits
     * the server reads (member and local type) are compared; the others record analysis
     * progress, which differs between a batch and a single-unit compilation.
     */
    private static void verifyTargeted(BridgeProtocol.Request req, Options o, String op,
            Map<String, String> files, List<String> keys, Object targeted) {
        String line;
        try {
            Object full = navigate(req, o, null, op, files, parse(files, o, req.uri, null, keys));
            com.google.gson.Gson gson = new com.google.gson.Gson();
            com.google.gson.JsonElement a = gson.toJsonTree(targeted);
            com.google.gson.JsonElement b = gson.toJsonTree(full);
            maskCompilerBits(a);
            maskCompilerBits(b);
            line = a.equals(b) ? "MATCH op=" + op
                    : "MISMATCH op=" + op + " uri=" + req.uri + " line=" + req.line + " char=" + req.character
                            + "\n  targeted=" + a + "\n  full=" + b;
        } catch (RuntimeException e) {
            line = "VERIFY-ERROR op=" + op + " " + e;
        }
        try {
            Files.writeString(Path.of(System.getenv("JDTLS_NAV_VERIFY")), line + "\n",
                    java.nio.file.StandardOpenOption.CREATE, java.nio.file.StandardOpenOption.APPEND);
        } catch (IOException | RuntimeException e) {
            System.err.println("NAV-TARGETED " + line);
        }
    }

    private static void maskCompilerBits(com.google.gson.JsonElement element) {
        if (element.isJsonObject()) {
            var object = element.getAsJsonObject();
            if (object.has("compilerBits") && object.get("compilerBits").isJsonPrimitive()) {
                object.addProperty("compilerBits", object.get("compilerBits").getAsInt() & (2 | 256));
            }
            for (var entry : object.entrySet()) {
                maskCompilerBits(entry.getValue());
            }
        } else if (element.isJsonArray()) {
            for (var item : element.getAsJsonArray()) {
                maskCompilerBits(item);
            }
        }
    }

    private static Object navigate(BridgeProtocol.Request req, Options o, ClassFileDesc cf,
            String op, Map<String, String> files, Units units) {
        if (op.equals("referencesByKeys")) {
            List<RawLocation> locs = referencesByKeys(units, req.searchKeys == null ? List.of() : req.searchKeys);
            NavDataResponse r = new NavDataResponse(req.id, locs, false);
            r.scannedLibraries = new ArrayList<>(units.scannedLibraries);
            r.sourceOutlines = units.sourceOutlines;
            r.binarySourceTypes = units.binarySourceTypes;
            return r;
        }
        if (!op.equals("highlight") && unresolvedSelection(units, req.line, req.character)) {
            // SelectionEngine (codeSelect) resolves the selected name even where
            // the compiler's recovery loses it (e.g. a Java 9 construct in a
            // 1.8 project); retry at the latest source level.
            Options latest = options(req);
            latest.sourceLevel = "99";
            Map<String, String> opts = new java.util.HashMap<>(req.options == null ? Map.of() : req.options);
            opts.remove("org.eclipse.jdt.core.compiler.source");
            opts.remove("org.eclipse.jdt.core.compiler.compliance");
            opts.remove("org.eclipse.jdt.core.compiler.codegen.targetPlatform");
            Units retry;
            BridgeOptions.setCurrent(opts);
            try {
                retry = parse(files, latest, req.uri, cf);
            } finally {
                BridgeOptions.setCurrent(req.options);
            }
            if (!unresolvedSelection(retry, req.line, req.character)) {
                retry.options = o;
                units = retry;
            }
        }
        List<RawLocation> result = switch (op) {
            case "definition" -> definition(units, req.line, req.character);
            case "typeDefinition" -> typeDefinition(units, req.line, req.character);
            case "declaration" -> declaration(units, req.line, req.character);
            case "superImplementation" -> superImplementation(units, req.line, req.character);
            case "implementation" -> implementations(units, req.line, req.character);
            case "references" -> references(units, req.line, req.character, true);
            case "referenceTargets" -> references(units, req.line, req.character, false);
            case "highlight" -> OccurrencesFinders.highlights(units.target, req.line, req.character);
            default -> List.of();
        };
        NavDataResponse r = new NavDataResponse(req.id, result == null ? List.of() : result, result == null);
        r.sourceOutlines = units.sourceOutlines;
        r.binarySourceTypes = units.binarySourceTypes;
        r.searchKeys = units.searched;
        r.sourceElements = !units.searched.isEmpty() && units.searchedSourceOnly;
        r.scannedLibraries = new ArrayList<>(units.scannedLibraries);
        return r;
    }

    private static boolean unresolvedSelection(Units units, int line, int character) {
        Unit u = units.target;
        if (u == null) {
            return false;
        }
        int offset = u.offset(line, character);
        if (offset < 0) {
            return false;
        }
        ASTNode node = NodeFinder.perform(u.cu, offset, 0);
        if (!(node instanceof SimpleName sn) || sn.getParent() instanceof LabeledStatement
                || sn.getParent() instanceof BreakStatement || sn.getParent() instanceof ContinueStatement) {
            return false;
        }
        return sn.resolveBinding() == null;
    }

    static Object classFileContents(BridgeProtocol.Request req) {
        ClassFileDesc cf = ClassFileService.complete(req.classFile);
        Map<String, String> attachments = req.sourceAttachments == null ? Map.of() : req.sourceAttachments;
        ClassFileContentsResponse response;
        if ("source".equals(req.provider)) {
            String source = cf == null ? null : ClassFileService.attachedSource(cf, attachments);
            response = new ClassFileContentsResponse(req.id, source == null ? "" : source);
            response.available = source != null;
            response.attachedSource = source != null;
        } else if ("fernflower".equals(req.provider)) {
            ClassFileService.Decompiled result = cf == null ? null : ClassFileService.decompileResult(cf, req.dumpOriginalLines);
            response = new ClassFileContentsResponse(req.id, result == null ? "" : result.content);
            response.available = result != null;
            response.rawLineMappings = result == null ? null : result.rawLineMappings;
        } else {
            response = new ClassFileContentsResponse(req.id, cf == null ? "" : ClassFileService.contents(cf, attachments));
            response.attachedSource = cf != null && ClassFileService.hasAttachedSource(cf, attachments);
            response.available = !response.contents.isEmpty();
        }
        return response;
    }

    static Object classFileInfo(BridgeProtocol.Request req) {
        return classFileInfo(req.id, req.files, options(req), req.fqn);
    }
}
