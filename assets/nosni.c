// LD_PRELOAD shim for the SoftEther VPN client service: drops the SNI extension it puts in every
// TLS ClientHello. SoftEther 5.x sends the server's IP literal as SNI (RFC 6066 forbids that);
// the censoring network fingerprints it, starves the tunnel and then blocks the server's
// IP:port. The Windows client and the openworld app send no SNI and get through.
#define _GNU_SOURCE
#include <dlfcn.h>

typedef struct ssl_st SSL;

#define SSL_CTRL_SET_TLSEXT_HOSTNAME 55 // SSL_set_tlsext_host_name() is a macro over SSL_ctrl()

long SSL_ctrl(SSL *s, int cmd, long larg, void *parg) {
    static long (*real)(SSL *, int, long, void *);
    if (cmd == SSL_CTRL_SET_TLSEXT_HOSTNAME)
        return 1; // report success, send nothing
    if (!real)
        real = (long (*)(SSL *, int, long, void *))dlsym(RTLD_NEXT, "SSL_ctrl");
    return real(s, cmd, larg, parg);
}
