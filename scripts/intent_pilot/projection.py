"""Check whether synthetic rows can be projected from a response by field path."""


def infer(rows, rendered):
    """Find a unique source field per rendered property, across all examples."""
    if len(rows) < 2 or len(rows) != len(rendered):
        raise ValueError('need paired rows')
    mapping = {}
    for prop in ('id', 'revision', 'author', 'text'):
        matches = [key for key in ('id', 'revision', 'author', 'text')
                   if all(type(row[key]) is type(view[prop]) and row[key] == view[prop]
                          for row, view in zip(rows, rendered, strict=True))]
        if len(matches) != 1:
            raise ValueError('ambiguous or unsupported projection')
        mapping[prop] = matches[0]
    if len(set(mapping.values())) != len(mapping):
        raise ValueError('aliased fields')
    return mapping


def project(mapping, row):
    return {prop: row[source] for prop, source in mapping.items()}
