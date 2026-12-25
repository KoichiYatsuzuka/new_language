import ast, json, os, sys
a = json.loads(sys.argv[1])
roots = a['path']
def find(name):
    parts, namespace = name.split('.'), False
    for r in roots:
        d = os.path.join(r, *parts)
        if os.path.isfile(os.path.join(d, '__init__.py')):
            return os.path.join(d, '__init__.py'), True
        if os.path.isfile(d + '.py'):
            return d + '.py', False
        namespace = namespace or os.path.isdir(d)
    return (None, True) if namespace else None
seen, files, queue = set(), [], list(a['modules'])
while queue:
    name = queue.pop()
    if not name or name in seen:
        continue
    seen.add(name)
    if '.' in name:
        queue.append(name.rpartition('.')[0])
    hit = find(name)
    if hit is None or hit[0] is None:
        continue
    path, is_pkg = hit
    files.append(os.path.abspath(path))
    with open(path, 'rb') as f:
        tree = ast.parse(f.read(), path)
    for node in ast.walk(tree):
        if isinstance(node, ast.Import):
            queue.extend(al.name for al in node.names)
        elif isinstance(node, ast.ImportFrom):
            if node.level:
                pkg = name if is_pkg else name.rpartition('.')[0]
                for _ in range(node.level - 1):
                    pkg = pkg.rpartition('.')[0]
                base = '.'.join(p for p in (pkg, node.module) if p)
            else:
                base = node.module or ''
            queue.append(base)
            queue.extend(base + '.' + al.name if base else al.name for al in node.names if al.name != '*')
for f in files:
    print(f)
