"""Check the reports from a full or filtered JVM fixture run."""

import argparse
from pathlib import Path
from xml.etree import ElementTree

parser = argparse.ArgumentParser(description=__doc__)
parser.add_argument("project", type=Path)
selection = parser.add_mutually_exclusive_group()
selection.add_argument("--method", choices=["calculatesTotal", "zeroQuantity"], default="calculatesTotal")
selection.add_argument("--full", action="store_true", help="expect both PriceTest methods")
selection.add_argument("--quantity", choices=["all", "bulk", "empty", "regular", "volume"])
selection.add_argument("--source", choices=["all", "large", "boxes-cost", "large-cost"])
parser.add_argument("--invocation", type=int, choices=[1, 2, 3])
args = parser.parse_args()
if args.invocation:
    if args.quantity not in ("regular", "volume") and args.source not in ("boxes-cost", "large-cost"):
        parser.error("--invocation requires a parameterized method")
    if args.invocation == 3 and args.source != "large-cost":
        parser.error("only Large.cost has a third invocation")

app = args.project / "app"
directories = [
    directory
    for directory in (app / "target/surefire-reports", app / "build/test-results/test")
    if directory.is_dir()
]
if len(directories) != 1:
    parser.error(f"expected one test report directory under {app}")
directory = directories[0]
gradle = directory.name == "test"
expected = []


def parameterized(owner, method, values):
    for index, value in enumerate(values, 1):
        name = f"[{index}] {value}" if gradle else f"{method}(int, int)[{index}]"
        skipped = args.invocation is not None and index != args.invocation
        expected.append((owner, name, skipped))


if args.source:
    reports = sorted(directory.glob("TEST-app.SourceTest*.xml"))
    boxes = "app.SourceTest$Packs$Boxes"
    large = boxes + "$Large"
    if args.source in ("all", "boxes-cost"):
        parameterized(boxes, "cost", ("4, 28", "5, 35"))
    if args.source in ("all", "large", "large-cost"):
        parameterized(large, "cost", ("10, 70", "12, 84", "15, 105"))
    elif gradle:
        # Gradle 9.2.1 discovers the descendant even when selecting only Boxes.cost.
        expected.append((large, "cost(int, int)", True))
elif args.quantity:
    reports = sorted(directory.glob("TEST-app.QuantityTest*.xml"))
    for method, owner, values in [
        ("regular", "app.QuantityTest", ("2, 14", "3, 21")),
        ("volume", "app.QuantityTest$Bulk", ("6, 42", "8, 56")),
    ]:
        if args.quantity in ("all", method) or (method == "volume" and args.quantity == "bulk"):
            parameterized(owner, method, values)
    if args.quantity in ("all", "bulk", "empty"):
        expected.append(("app.QuantityTest$Bulk", "empty", False))
else:
    reports = list(directory.glob("TEST-app.PriceTest.xml"))
    methods = ["calculatesTotal", "zeroQuantity"] if args.full else [args.method]
    expected = [("app.PriceTest", method, False) for method in methods]

actual = []
for report in reports:
    suite = ElementTree.parse(report).getroot()
    cases = suite.findall("testcase")
    # Surefire 3.5.4 can report tests="0" on the outer suite while listing all nested cases.
    for field in ("errors", "failures"):
        if suite.get(field) != "0":
            parser.error(f"{report}: {field}={suite.get(field)}")
    for case in cases:
        if case.find("failure") is not None or case.find("error") is not None:
            parser.error(f"{report}: failed test {case.get('name')}")
        actual.append((case.get("classname", ""), case.get("name", "").removesuffix("()"),
                       case.find("skipped") is not None))
if sorted(actual) != sorted(expected):
    parser.error(f"expected {expected}, found {actual}")
print(f"{directory} OK: " + ", ".join(name for _, name, skipped in actual if not skipped))
