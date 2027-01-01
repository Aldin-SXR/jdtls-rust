package com.jdtls.ecjbridge;

import com.jdtls.ecjbridge.ClassFileService.ClassFileDesc;
import com.jdtls.ecjbridge.NavigationDataService.Options;
import com.jdtls.ecjbridge.NavigationDataService.RawLocation;
import com.jdtls.ecjbridge.NavigationDataService.Unit;
import java.lang.reflect.InvocationTargetException;
import java.util.ArrayList;
import java.util.List;
import java.util.Map;
import org.eclipse.jdt.core.Signature;
import org.eclipse.jdt.core.compiler.CharOperation;
import org.eclipse.jdt.core.dom.*;
import org.eclipse.jdt.core.search.SearchPattern;
import org.eclipse.jdt.internal.compiler.DefaultErrorHandlingPolicies;
import org.eclipse.jdt.internal.compiler.classfmt.ClassFileReader;
import org.eclipse.jdt.internal.compiler.classfmt.ClassFormatException;
import org.eclipse.jdt.internal.compiler.env.AccessRestriction;
import org.eclipse.jdt.internal.compiler.env.IBinaryAnnotation;
import org.eclipse.jdt.internal.compiler.env.IBinaryField;
import org.eclipse.jdt.internal.compiler.env.IBinaryMethod;
import org.eclipse.jdt.internal.compiler.env.IBinaryType;
import org.eclipse.jdt.internal.compiler.env.ICompilationUnit;
import org.eclipse.jdt.internal.compiler.env.ISourceType;
import org.eclipse.jdt.internal.compiler.impl.CompilerOptions;
import org.eclipse.jdt.internal.compiler.impl.ITypeRequestor;
import org.eclipse.jdt.internal.compiler.lookup.BinaryTypeBinding;
import org.eclipse.jdt.internal.compiler.lookup.FieldBinding;
import org.eclipse.jdt.internal.compiler.lookup.LookupEnvironment;
import org.eclipse.jdt.internal.compiler.lookup.MethodBinding;
import org.eclipse.jdt.internal.compiler.lookup.PackageBinding;
import org.eclipse.jdt.internal.compiler.lookup.ReferenceBinding;
import org.eclipse.jdt.internal.compiler.lookup.TypeBinding;
import org.eclipse.jdt.internal.compiler.problem.DefaultProblemFactory;
import org.eclipse.jdt.internal.compiler.problem.ProblemReporter;
import org.eclipse.jdt.internal.core.search.matching.ClassFileMatchLocator;
import org.eclipse.jdt.internal.core.search.matching.TypeReferenceLocator;
import org.eclipse.jdt.internal.core.search.matching.TypeReferencePattern;

/**
 * References in class files without attached source, as JDT finds them.
 *
 * <p>{@code ClassFileMatchLocator} never looks at the code of such a class: it
 * reports the annotations and the declared members whose binding matches the
 * pattern. jdt.ls then decompiles the class and answers with the occurrences of
 * the reported member ({@code JDTUtils.searchDecompiledSources}). Only classes
 * with a reported member are decompiled.
 *
 * <p>Two differences are deliberate. JDT reads a class of the runtime image from
 * {@code jrt-fs.jar}, which lacks it, unless the Java model has the class open, so
 * its answer depends on what the session did before; every class is read here. And
 * where jdt.ls fails the request, because the occurrences finder was not
 * initialized, only that member is left out.
 */
final class BinaryMemberReferences implements ITypeRequestor {

    /** A reported handle: what {@code ClassFileVisitor} reads of an {@code IJavaElement}. */
    private record Member(int kind, String name, String[] parameters) {}

    private static final int TYPE = 0, METHOD = 1, FIELD = 2;

    private final IBinding element;
    private final Options options;
    private final boolean includeDeclaration;
    private final LookupEnvironment environment;
    /** Binary name of the type searched for, or of the one declaring the member. */
    private final String owner;
    private final TypeReferencePattern typePattern;
    private final TypeReferenceLocator typeLocator;
    private MethodBinding method;

    /** @param signature the parameterized type selected, as a signature, or null */
    BinaryMemberReferences(IBinding element, ITypeBinding declaring, ClassFileDesc home, String signature,
            boolean includeDeclaration, Options options) {
        this.element = element;
        this.options = options;
        this.includeDeclaration = includeDeclaration;
        CompilerOptions compilerOptions = new CompilerOptions(BridgeOptions.map(options.sourceLevel));
        ProblemReporter reporter = new ProblemReporter(DefaultErrorHandlingPolicies.proceedWithAllProblems(),
                compilerOptions, new DefaultProblemFactory());
        environment = new LookupEnvironment(this, compilerOptions, reporter,
                new InMemoryNameEnvironment(Map.of(), options.classpath));
        environment.mayTolerateMissingType = true;
        ITypeBinding type = declaring.getTypeDeclaration();
        String binaryName = type.getBinaryName();
        owner = binaryName == null ? "" : binaryName;
        if (element instanceof ITypeBinding) {
            String qualified = type.getQualifiedName();
            String simple = type.getName();
            String qualification = qualified.length() > simple.length()
                    ? qualified.substring(0, qualified.length() - simple.length() - 1) : "";
            typePattern = new TypeReferencePattern(qualification.toCharArray(), simple.toCharArray(), signature,
                    SearchPattern.R_EXACT_MATCH | SearchPattern.R_CASE_SENSITIVE | SearchPattern.R_ERASURE_MATCH);
            typeLocator = new TypeReferenceLocator(typePattern);
        } else {
            typePattern = null;
            typeLocator = null;
        }
        if (element instanceof IMethodBinding target && home != null) {
            BinaryTypeBinding binding = binding(reader(home));
            if (binding != null) {
                String selector = target.isConstructor() ? "<init>" : target.getName();
                for (MethodBinding candidate : binding.availableMethods()) {
                    if (selector.equals(new String(candidate.selector)) && sameParameters(candidate, target)) {
                        method = candidate;
                        break;
                    }
                }
            }
        }
    }

    // ── ClassFileMatchLocator ─────────────────────────────────────────────

    /**
     * The search of the class files of one top-level type: the locations jdt.ls
     * answers for their matches, in the order JDT reports them. The members are
     * matched here, on the thread of the bindings; decompiling the type and finding
     * the occurrences, nearly all of the work, can run on any other. Null without a
     * match.
     */
    java.util.function.Supplier<List<RawLocation>> search(List<ClassFileDesc> candidates) {
        java.util.Map<ClassFileDesc, List<Member>> matched = new java.util.LinkedHashMap<>();
        for (ClassFileDesc candidate : candidates) {
            List<Member> members = members(candidate);
            if (!members.isEmpty()) matched.put(candidate, members);
        }
        if (matched.isEmpty()) return null;
        return () -> {
            List<RawLocation> out = new ArrayList<>();
            // Every class file of the type has the same decompiled text.
            Unit unit = null;
            for (var match : matched.entrySet()) {
                ClassFileService.complete(match.getKey());
                if (unit == null) unit = NavigationDataService.parseClassFile(match.getKey(), options, false);
                if (unit == null) return out;
                unit.classFile = match.getKey();
                for (Member member : match.getValue()) occurrences(unit, member, out);
            }
            return out;
        };
    }

    private List<Member> members(ClassFileDesc desc) {
        ClassFileReader reader = reader(desc);
        List<Member> out = new ArrayList<>();
        if (reader == null) return out;
        boolean home = owner.equals(new String(reader.getName()).replace('/', '.'));
        // Only a type is mentioned by other classes' declarations; a field or
        // constructor is declared by its own type and a method by its subtypes too.
        if (!(element instanceof ITypeBinding) && !home
                && (method == null || method.isConstructor() || !declares(reader, method.selector))) return out;
        if (typePattern != null) annotated(reader, out);
        if (home && includeDeclaration && element instanceof ITypeBinding) {
            out.add(new Member(TYPE, new String(reader.getSourceName()), null));
            return out;
        }
        BinaryTypeBinding binding = binding(reader);
        if (binding == null) return out;
        String constructorName = new String(binding.compoundName[binding.compoundName.length - 1]);
        if (!(element instanceof IVariableBinding)) {
            for (MethodBinding candidate : binding.availableMethods()) {
                if (typeLocator != null ? typeLocator.resolveLevel(candidate) != ACCURATE : !matches(candidate)) continue;
                char[] signature = candidate.genericSignature();
                if (signature == null) signature = candidate.signature();
                out.add(new Member(METHOD, candidate.isConstructor() ? constructorName : new String(candidate.selector),
                        parameterTypes(signature)));
            }
        }
        if (!(element instanceof IMethodBinding)) {
            for (FieldBinding candidate : binding.availableFields()) {
                String name = new String(candidate.name);
                if (typeLocator != null ? typeLocator.resolveLevel(candidate) == ACCURATE
                        : home && name.equals(element.getName())) {
                    out.add(new Member(FIELD, name, null));
                }
            }
        }
        return out;
    }

    /** {@code PatternLocator.ACCURATE_MATCH}. */
    private static final int ACCURATE = 3;

    private static boolean declares(ClassFileReader reader, char[] selector) {
        IBinaryMethod[] methods = reader.getMethods();
        if (methods != null) for (IBinaryMethod candidate : methods) {
            if (CharOperation.equals(candidate.getSelector(), selector)) return true;
        }
        return false;
    }

    private static final java.lang.reflect.Method CHECK_ANNOTATIONS;
    static {
        try {
            CHECK_ANNOTATIONS = ClassFileMatchLocator.class.getDeclaredMethod("checkAnnotations",
                    TypeReferencePattern.class, IBinaryAnnotation[].class, long.class);
            CHECK_ANNOTATIONS.setAccessible(true);
        } catch (NoSuchMethodException e) {
            throw new ExceptionInInitializerError(e);
        }
    }

    private final ClassFileMatchLocator classFileLocator = new ClassFileMatchLocator();

    private boolean annotated(IBinaryAnnotation[] annotations, long tagBits) {
        try {
            return (Boolean) CHECK_ANNOTATIONS.invoke(classFileLocator, typePattern, annotations, tagBits);
        } catch (IllegalAccessException | InvocationTargetException e) {
            throw new IllegalStateException(e);
        }
    }

    /** {@code ClassFileMatchLocator.matchAnnotations}. */
    private void annotated(ClassFileReader reader, List<Member> out) {
        if (annotated(reader.getAnnotations(), reader.getTagBits())) {
            out.add(new Member(TYPE, new String(reader.getSourceName()), null));
        }
        IBinaryMethod[] methods = reader.getMethods();
        if (methods != null) for (IBinaryMethod candidate : methods) {
            if (!annotated(candidate.getAnnotations(), candidate.getTagBits())) continue;
            String type = new String(reader.getName());
            out.add(new Member(METHOD, candidate.isConstructor() ? type.substring(type.lastIndexOf('/') + 1)
                    : new String(candidate.getSelector()), parameterTypes(candidate.getMethodDescriptor())));
        }
        IBinaryField[] fields = reader.getFields();
        if (fields != null) for (IBinaryField candidate : fields) {
            if (annotated(candidate.getAnnotations(), candidate.getTagBits())) {
                out.add(new Member(FIELD, new String(candidate.getName()), null));
            }
        }
    }

    private static String[] parameterTypes(char[] signature) {
        return CharOperation.toStrings(Signature.getParameterTypes(ClassFileMatchLocator.convertClassFileFormat(signature)));
    }

    // ── MethodLocator ─────────────────────────────────────────────────────

    /** {@code MethodLocator.resolveLevel} and {@code ConstructorLocator.resolveLevel} for an accurate match. */
    private boolean matches(MethodBinding candidate) {
        if (method == null || !CharOperation.equals(candidate.selector, method.selector)
                || candidate.parameters.length != method.parameters.length) return false;
        boolean overriding = false;
        for (int i = 0; i < candidate.parameters.length; i++) {
            if (sameType(candidate.parameters[i], method.parameters[i])) continue;
            if (!candidate.parameters[i].isTypeVariable()) return false;
            overriding = true;
        }
        if (overriding && (candidate.isStatic() || candidate.isPrivate()
                || candidate != method && !environment.methodVerifier().doesMethodOverride(candidate, method))) return false;
        ReferenceBinding declaring = candidate.declaringClass;
        if (TypeBinding.equalsEquals(declaring, method.declaringClass)) return true;
        if (candidate.isConstructor() || candidate.isStatic() || candidate.isPrivate()) return false;
        // The pattern's declaring type has to be in the package of the candidate, or below it.
        char[] qualification = method.declaringClass.qualifiedPackageName();
        if (declaring.fPackage != null && CharOperation.compareWith(qualification,
                declaring.fPackage.shortReadableName()) != 0) return false;
        if (candidate.isDefault() && !CharOperation.equals(declaring.qualifiedPackageName(), qualification)) return false;
        return declaring.findSuperTypeOriginatingFrom(method.declaringClass) != null;
    }

    /** A type variable is matched by its name, any other type by its erasure. */
    private static boolean sameType(TypeBinding candidate, TypeBinding target) {
        if (candidate.dimensions() != target.dimensions()) return false;
        TypeBinding left = candidate.leafComponentType(), right = target.leafComponentType();
        if (left.isTypeVariable() || right.isTypeVariable()) {
            return left.isTypeVariable() && right.isTypeVariable() && CharOperation.equals(left.sourceName(), right.sourceName());
        }
        return CharOperation.equals(left.erasure().signature(), right.erasure().signature());
    }

    private static boolean sameParameters(MethodBinding candidate, IMethodBinding target) {
        ITypeBinding[] parameters = target.getMethodDeclaration().getParameterTypes();
        if (candidate.parameters.length != parameters.length) return false;
        for (int i = 0; i < parameters.length; i++) {
            String name = parameters[i].getErasure().getBinaryName();
            if (name == null) return false;
            String descriptor = parameters[i].isPrimitive() || parameters[i].isArray() ? name : "L" + name + ";";
            if (!descriptor.replace('.', '/').equals(new String(candidate.parameters[i].erasure().signature()))) return false;
        }
        return true;
    }

    // ── Bindings ──────────────────────────────────────────────────────────

    private static ClassFileReader reader(ClassFileDesc desc) {
        byte[] bytes = ClassFileService.bytes(desc);
        if (bytes == null) return null;
        try {
            return new ClassFileReader(bytes, desc.binaryPath().toCharArray(), true);
        } catch (ClassFormatException e) {
            return null;
        }
    }

    private BinaryTypeBinding binding(ClassFileReader reader) {
        if (reader == null) return null;
        try {
            // MatchLocator.cacheBinaryType: a member type needs its enclosing types first.
            char[] enclosing = reader.getEnclosingTypeName();
            if (enclosing != null) environment.getType(CharOperation.splitOn('/', enclosing));
            BinaryTypeBinding created = environment.cacheBinaryType(reader, null);
            if (created != null) return created;
            return environment.getCachedType(CharOperation.splitOn('/', reader.getName())) instanceof BinaryTypeBinding known
                    ? known : null;
        } catch (org.eclipse.jdt.internal.compiler.problem.AbortCompilation unresolvable) {
            return null;
        }
    }

    @Override
    public void accept(IBinaryType type, PackageBinding pkg, AccessRestriction restriction) {
        environment.createBinaryTypeFrom(type, pkg, restriction);
    }

    @Override
    public void accept(ICompilationUnit unit, AccessRestriction restriction) {
        // The environment has no sources.
    }

    @Override
    public void accept(ISourceType[] types, PackageBinding pkg, AccessRestriction restriction) {
        // The environment has no sources.
    }

    // ── JDTUtils.searchDecompiledSources ──────────────────────────────────

    private static void occurrences(Unit unit, Member member, List<RawLocation> out) {
        ClassFileVisitor visitor = new ClassFileVisitor(member);
        unit.cu.accept(visitor);
        ASTNode node = visitor.found;
        if (node == null) {
            out.add(NavigationDataService.emptyLocation(unit.classFile));
            return;
        }
        // jdt.ls never initializes the finder for an invocation.
        if (node instanceof MethodInvocation) return;
        List<OccurrencesFinders.Occurrence> occurrences = OccurrencesFinders.occurrences(unit.cu,
                node instanceof MethodDeclaration declaration ? declaration.getName() : node);
        if (occurrences == null) return;
        for (OccurrencesFinders.Occurrence occurrence : occurrences) {
            RawLocation location = unit.location(occurrence.offset, occurrence.length);
            location.syntaxAncestors = List.of();
            out.add(location);
        }
    }

    /** {@code JDTUtils.ClassFileVisitor}: the last node taken for the member. */
    private static final class ClassFileVisitor extends ASTVisitor {
        private final Member member;
        ASTNode found;

        ClassFileVisitor(Member member) {
            this.member = member;
        }

        @Override
        public boolean visit(SimpleName node) {
            if (!member.name.equals(node.getIdentifier())) return true;
            boolean matches = switch (node.getParent().getNodeType()) {
                case ASTNode.FIELD_DECLARATION, ASTNode.ENUM_CONSTANT_DECLARATION, ASTNode.ENUM_DECLARATION,
                        ASTNode.FIELD_ACCESS -> member.kind != METHOD;
                case ASTNode.EXPRESSION_METHOD_REFERENCE -> member.kind == METHOD;
                case ASTNode.TYPE_DECLARATION, ASTNode.VARIABLE_DECLARATION_FRAGMENT,
                        ASTNode.VARIABLE_DECLARATION_STATEMENT, ASTNode.VARIABLE_DECLARATION_EXPRESSION -> true;
                default -> false;
            };
            if (matches) found = node;
            return !matches;
        }

        @Override
        public boolean visit(MethodInvocation node) {
            if (member.kind != METHOD || !member.name.equals(node.getName().getIdentifier())) return true;
            // jdt.ls compares the parameters with the type arguments.
            List<?> arguments = node.typeArguments();
            String[] types = new String[arguments.size()];
            for (int i = 0; i < types.length; i++) types[i] = signature((Type) arguments.get(i));
            return !take(node, types);
        }

        @Override
        public boolean visit(MethodDeclaration node) {
            if (member.kind != METHOD || !member.name.equals(node.getName().getIdentifier())) return true;
            IMethodBinding binding = node.resolveBinding();
            if (binding != null) {
                ITypeBinding[] parameters = binding.getParameterTypes();
                if (parameters.length != member.parameters.length) return false;
                String[] types = new String[parameters.length];
                for (int i = 0; i < types.length; i++) {
                    types[i] = Signature.createTypeSignature(parameters[i].getQualifiedName(), true);
                }
                if (take(node, types)) return false;
            }
            List<?> parameters = node.parameters();
            String[] types = new String[parameters.size()];
            for (int i = 0; i < types.length; i++) {
                SingleVariableDeclaration parameter = (SingleVariableDeclaration) parameters.get(i);
                int dimensions = parameter.getExtraDimensions() + (node.isVarargs() && i == types.length - 1 ? 1 : 0);
                types[i] = Signature.createArraySignature(signature(parameter.getType()), dimensions);
            }
            return !take(node, types);
        }

        private boolean take(ASTNode node, String[] types) {
            if (!java.util.Arrays.equals(member.parameters, types)) return false;
            found = node;
            return true;
        }

        private static String signature(Type type) {
            String signature = org.eclipse.jdt.internal.core.util.Util.getSignature(type);
            String qualifier = Signature.getSignatureQualifier(signature);
            String name = Signature.getSignatureSimpleName(signature);
            return Signature.createTypeSignature(qualifier.isEmpty() ? name : qualifier + "." + name, true);
        }
    }
}
