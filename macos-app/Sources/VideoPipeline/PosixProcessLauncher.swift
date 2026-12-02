#if os(macOS)
    import Darwin
    import Dispatch
    import Foundation
    import VideoPipelineCore

    enum PosixLaunchError: Error, LocalizedError {
        case pipeFailed(Int32)
        case setupFailed(String, Int32)
        case spawnFailed(String, Int32)

        var errorDescription: String? {
            switch self {
            case .pipeFailed(let code):
                return "Cannot create output pipe: \(String(cString: strerror(code)))"
            case .setupFailed(let step, let code):
                return "Cannot prepare process start (\(step)): \(String(cString: strerror(code)))"
            case .spawnFailed(let path, let code):
                return "Cannot start \(path): \(String(cString: strerror(code)))"
            }
        }
    }

    final class PosixChildProcess: ChildProcess {
        let pid: Int32

        init(pid: Int32) {
            self.pid = pid
        }

        /// SIGTERM to the child only; the service stops its own children.
        func terminate() {
            _ = kill(pid, SIGTERM)
        }

        /// SIGKILL to the whole process group. The child leads its own group (POSIX_SPAWN_SETPGROUP with
        /// group 0), so the group id equals the pid. A missing group (ESRCH) is ignored.
        func killGroup() {
            _ = kill(-pid, SIGKILL)
        }
    }

    /// Starts services with `posix_spawn`, **directly** (no shell, no wrapper): `VP_EXIT_WITH_PARENT`
    /// (#277) watches the parent PID, which must be the app. The child gets its own process group so
    /// SIGKILL can reach leftover grandchildren (ffmpeg, SvtAv1EncApp). stdin is `/dev/null`, stdout and
    /// stderr share one pipe (one ordered log stream), and no other file descriptor of the app leaks into
    /// the child (POSIX_SPAWN_CLOEXEC_DEFAULT).
    final class PosixProcessLauncher: ProcessLauncher {
        func launch(
            _ command: LaunchCommand,
            environment: [String: String],
            output: @escaping (Data) -> Void,
            exit onExit: @escaping (ExitStatus) -> Void
        ) throws -> ChildProcess {
            var fds: [Int32] = [0, 0]
            guard pipe(&fds) == 0 else {
                throw PosixLaunchError.pipeFailed(errno)
            }
            let readFD = fds[0]
            let writeFD = fds[1]
            _ = fcntl(readFD, F_SETFD, FD_CLOEXEC)
            _ = fcntl(writeFD, F_SETFD, FD_CLOEXEC)

            var attributes: posix_spawnattr_t? = nil
            var actions: posix_spawn_file_actions_t? = nil
            posix_spawnattr_init(&attributes)
            posix_spawn_file_actions_init(&actions)
            defer {
                posix_spawnattr_destroy(&attributes)
                posix_spawn_file_actions_destroy(&actions)
            }

            let argvStrings = [command.executable] + command.arguments
            let envStrings = environment.map { "\($0.key)=\($0.value)" }
            var argv: [UnsafeMutablePointer<CChar>?] = argvStrings.map { strdup($0) } + [nil]
            var envp: [UnsafeMutablePointer<CChar>?] = envStrings.map { strdup($0) } + [nil]
            defer {
                for pointer in argv { free(pointer) }
                for pointer in envp { free(pointer) }
            }

            var pid: pid_t = 0
            var rc = posix_spawnattr_setflags(&attributes, Int16(POSIX_SPAWN_SETPGROUP | POSIX_SPAWN_CLOEXEC_DEFAULT))
            if rc == 0 { rc = posix_spawnattr_setpgroup(&attributes, 0) }
            if rc == 0 { rc = posix_spawn_file_actions_addopen(&actions, 0, "/dev/null", O_RDONLY, 0) }
            if rc == 0 { rc = posix_spawn_file_actions_adddup2(&actions, writeFD, 1) }
            if rc == 0 { rc = posix_spawn_file_actions_adddup2(&actions, writeFD, 2) }
            if rc != 0 {
                close(readFD)
                close(writeFD)
                throw PosixLaunchError.setupFailed("spawn attributes", rc)
            }

            // posix_spawn does not search PATH; posix_spawnp does (only for bare names, e.g. in development).
            if command.executable.contains("/") {
                rc = posix_spawn(&pid, command.executable, &actions, &attributes, &argv, &envp)
            } else {
                rc = posix_spawnp(&pid, command.executable, &actions, &attributes, &argv, &envp)
            }
            // The parent must not keep the write end open, or the reader never sees EOF.
            close(writeFD)
            if rc != 0 {
                close(readFD)
                throw PosixLaunchError.spawnFailed(command.executable, rc)
            }

            let childPID = pid
            let readerDone = DispatchSemaphore(value: 0)

            DispatchQueue.global(qos: .utility).async {
                let capacity = 8192
                var buffer = [UInt8](repeating: 0, count: capacity)
                while true {
                    let count = read(readFD, &buffer, capacity)
                    if count > 0 {
                        output(Data(buffer[0..<count]))
                    } else if count < 0 && errno == EINTR {
                        continue
                    } else {
                        break
                    }
                }
                close(readFD)
                readerDone.signal()
            }

            DispatchQueue.global(qos: .utility).async {
                var status: Int32 = 0
                var result: pid_t
                repeat {
                    result = waitpid(childPID, &status, 0)
                } while result < 0 && errno == EINTR
                let exitStatus: ExitStatus = result < 0 ? .exited(-1) : ExitStatus(waitStatus: status)
                // A grandchild that still holds the pipe must not delay the exit report forever.
                _ = readerDone.wait(timeout: .now() + 1)
                onExit(exitStatus)
            }

            return PosixChildProcess(pid: childPID)
        }
    }
#endif
