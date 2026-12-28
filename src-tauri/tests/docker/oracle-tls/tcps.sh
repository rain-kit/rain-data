#!/bin/bash
# 加一个 TCPS 监听（2484）。钱包先复制到容器里，挂载目录的权限可能不能被监听进程读取。
W=/opt/oracle/tcps
A=$ORACLE_HOME/network/admin
mkdir -p $W && cp /tcps/server/cwallet.sso $W/ && chmod 600 $W/cwallet.sso
if ! grep -q TCPS $A/listener.ora; then
  sed -i 's/^\( *\)(ADDRESS = (PROTOCOL = TCP).*/&\n      (ADDRESS = (PROTOCOL = TCPS)(HOST=)(PORT = 2484))/' $A/listener.ora
  for f in listener.ora sqlnet.ora; do
    printf 'WALLET_LOCATION = (SOURCE = (METHOD = FILE)(METHOD_DATA = (DIRECTORY = %s)))\nSSL_CLIENT_AUTHENTICATION = FALSE\n' $W >> $A/$f
  done
fi
lsnrctl stop
lsnrctl start
echo 'ALTER SYSTEM REGISTER;' | sqlplus -s / as sysdba
