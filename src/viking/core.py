"""Core functionality such as loading the configuration file and Python-Rust interop."""

import atexit
import sys
import typing
from pathlib import Path

from . import _core, ui

# ======= module =======

# While we could use a process-wide static singleton in Rust,
# it will not play nicely going forward with Python's
# multi-interpreter support. See pyapi.rs for more information

# Any Rust code that needs this global state should
# take core_state (State in Rust) as the first parameter


def _init_core_state():
    return _core.init_core_state(sys.executable, sys.argv[0])


core_state = _init_core_state()
"""@private"""


@atexit.register
def _fint_core():
    _core.fini_core_state(core_state)


_config = None


def get_config() -> Config:
    """Get the config object loaded from the project configuration file"""
    global _config
    if _config is None:
        # config is immutable once loaded
        _config = core_state.clone_config()
    return _config


# ======= command =======


def run_json_command(cmd: _core.PyCmd) -> typing.NoReturn:
    """@private Execute a command received from Rust"""
    match cmd:
        case _core.PyCmd.AsmDiffer(args):
            try:
                # need this here to avoid circular import
                from .asm_differ import asm_differ

                ui.step("launching asm-differ...")
                asm_differ(args)
            except KeyboardInterrupt:
                # treat the same as exiting normally
                pass
            sys.exit(0)
        case _core.PyCmd.AsmDifferOptionalArgsHelp():
            # need this here to avoid circular import
            from .asm_differ import asm_differ_optional_arguments_help

            print(asm_differ_optional_arguments_help())
            sys.exit(0)
        case _:
            raise Exception(f"unknown json command: {cmd}")  # noqa: TRY002


# ======= config =======

# type re-exports
Config = _core.Config
ConfigRepo = _core.ConfigRepo
ConfigCheckMismatch = _core.ConfigCheckMismatch
ConfigCheckMismatchAsmDiffer = _core.ConfigCheckMismatchAsmDiffer
ConfigDecompMe = _core.ConfigDecompMe
ConfigDecompMeTarget = _core.ConfigDecompMeTarget


def find_tool(tool: str) -> Path:
    """Find a tool binary. Returns the absolute path"""
    return _core.find_tool(core_state, tool)


# ======= demangle =======

demangle = _core.demangle_or_as_is
raw_or_demangled_contains = _core.raw_or_demangled_contains

# ======= compdb =======

CompDbEntry = _core.CompDbEntry
CompDbSrcToObjMap = dict[str, str]


def load_compilation_database_entry(
    source_file: str, version: str | None = None
) -> CompDbEntry:
    """Efficiently load a single entry from the compilation database, using the file as the key."""
    return _core.load_compilation_database_entry(core_state, source_file, version)


def load_compilation_database_entry_at(
    path: str | Path, source_file: str
) -> CompDbEntry:
    """Efficently load a single entry from the compilation database from the given path, using the file as the key."""
    return _core.load_compilation_database_entry_at(str(path), source_file)


def load_compilation_database_src_to_obj(
    version: str | None = None,
) -> CompDbSrcToObjMap:
    """Load the mapping of source file paths to object file paths.

    The output is the raw data read from the JSON compilation database. Source files or object files
    may not actually exist if the compilation database is outdated. The object file also may not be
    the current one linked into the target ELF, if it is compiled after the ELF was last
    successfully linked.
    """
    return _core.load_compilation_database_src_to_obj(core_state, version)


def load_compilation_database_src_to_obj_at(path: str | Path) -> CompDbSrcToObjMap:
    """Like `load_compilation_database_src_to_obj`, but loads a specific `compile_commands.json` file"""
    return _core.load_compilation_database_src_to_obj_at(str(path))
