import pathlib
import subprocess
import tempfile


def main():
    source = pathlib.Path(__file__).with_name("usb_manager_test.c")
    with tempfile.TemporaryDirectory(prefix="p2l-usb-manager-") as directory:
        root = pathlib.Path(directory)
        binary = root / "test"
        subprocess.run([
            "cc", "-O2", "-Wall", "-Wextra", "-Werror",
            f'-DMANAGER_ROOT="{root / "g1"}"',
            f'-DMANAGER_STATE="{root / "guard"}"',
            str(source), "-o", str(binary),
        ], check=True)
        subprocess.run([str(binary)], check=True)


if __name__ == "__main__":
    main()
