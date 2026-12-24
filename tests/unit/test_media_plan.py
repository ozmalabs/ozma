"""Keep the editable graph and the execution plan in agreement."""

from graphlib import TopologicalSorter
from pathlib import Path
import re
import xml.etree.ElementTree as ET

import pytest

pytestmark = pytest.mark.unit
PLAN = Path(__file__).resolve().parents[2] / 'docs/media-migration/remaining.md'


def test_media_plan_defers_review_until_release():
    diagram = ET.parse(PLAN.with_suffix('.drawio'))
    edges = {(edge.attrib['source'], edge.attrib['target'])
             for edge in diagram.findall('.//mxCell[@edge="1"]')}
    mermaid = PLAN.read_text().split('```mermaid\n', 1)[1].split('```', 1)[0]
    assert edges == set(re.findall(r'^  ([A-Z]).*? --> ([A-Z])', mermaid, re.M))
    graph = TopologicalSorter()
    for source, target in edges:
        graph.add(target, source)
    assert set(graph.static_order()) == set('KBLRTISWDPGAC')
    # Deferred approval must still precede cutover, without holding up
    # candidate builds, replay or disposable rollback rehearsals.
    assert {target for source, target in edges if source == 'A'} == {'C'}
    assert {source for source, target in edges if target == 'C'} == set('AGWD')
