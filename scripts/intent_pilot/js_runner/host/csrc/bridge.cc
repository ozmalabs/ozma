#include <node.h>

// Tiny extern "C" bridge so the Rust binary can call the pinned C++ entry point
// exported by libnode.so.127 without reproducing Node's C++ ABI in Rust.
extern "C" int ozma_node_start(int argc, char** argv) {
  return node::Start(argc, argv);
}
