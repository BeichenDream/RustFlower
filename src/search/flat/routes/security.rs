//! Spring Security 6.3.3 FilterOrderRegistration assigns these relative positions.
//! A registered position does not imply an instance is present in a chain.
use super::{invalid_id, Builder, HashMap, Result, U32, NO_NAME};

fn standard_slot(name: &str) -> Option<i32> {
  let rank = if name == "org/springframework/web/filter/CorsFilter" { 9 } else {
    match name.strip_prefix("org/springframework/security/")? {
      "web/session/DisableEncodeUrlFilter" => 1,
      "web/session/ForceEagerSessionCreationFilter" => 2,
      "web/access/channel/ChannelProcessingFilter" => 3,
      "web/context/request/async/WebAsyncManagerIntegrationFilter" => 5,
      "web/context/SecurityContextHolderFilter" => 6,
      "web/context/SecurityContextPersistenceFilter" => 7,
      "web/header/HeaderWriterFilter" => 8,
      "web/csrf/CsrfFilter" => 10,
      "web/authentication/logout/LogoutFilter" => 11,
      "oauth2/client/web/OAuth2AuthorizationRequestRedirectFilter" => 12,
      "saml2/provider/service/web/Saml2WebSsoAuthenticationRequestFilter" => 13,
      "web/authentication/preauth/x509/X509AuthenticationFilter" => 14,
      "web/authentication/preauth/AbstractPreAuthenticatedProcessingFilter" => 15,
      "cas/web/CasAuthenticationFilter" => 16,
      "oauth2/client/web/OAuth2LoginAuthenticationFilter" => 17,
      "saml2/provider/service/web/authentication/Saml2WebSsoAuthenticationFilter" => 18,
      "web/authentication/UsernamePasswordAuthenticationFilter" => 19,
      "web/authentication/ui/DefaultLoginPageGeneratingFilter" => 21,
      "web/authentication/ui/DefaultLogoutPageGeneratingFilter" => 22,
      "web/session/ConcurrentSessionFilter" => 23,
      "web/authentication/www/DigestAuthenticationFilter" => 24,
      "oauth2/server/resource/web/authentication/BearerTokenAuthenticationFilter" => 25,
      "web/authentication/www/BasicAuthenticationFilter" => 26,
      "web/savedrequest/RequestCacheAwareFilter" => 27,
      "web/servletapi/SecurityContextHolderAwareRequestFilter" => 28,
      "web/jaasapi/JaasApiIntegrationFilter" => 29,
      "web/authentication/rememberme/RememberMeAuthenticationFilter" => 30,
      "web/authentication/AnonymousAuthenticationFilter" => 31,
      "oauth2/client/web/OAuth2AuthorizationCodeGrantFilter" => 32,
      "web/session/SessionManagementFilter" => 33,
      "web/access/ExceptionTranslationFilter" => 34,
      "web/access/intercept/FilterSecurityInterceptor" => 35,
      "web/access/intercept/AuthorizationFilter" => 36,
      "web/authentication/switchuser/SwitchUserFilter" => 37,
      _ => return None,
    }
  };
  Some(rank * 100)
}

impl Builder {
  pub(super) fn resolve_security_slots(&mut self) -> Result<()> {
    if self.security.is_empty() { return Ok(()); }
    let text = |id: U32| self.names.entries.get(id.get() as usize).map(|s| s.as_str()).unwrap_or_default();
    let mut custom = HashMap::<U32, i32>::default();
    let mut parents = None;
    // The bytecode reader emits one chain followed by its registrations.
    // Resolve before the global route sort, while this order is intact.
    for row in &self.routes {
      match text(row.kind) {
        "security_chain" => { custom.clear(); continue; }
        "security_filter" => {}
        _ => continue,
      }
      let filter = self.security.get_mut(row.details.get() as usize).ok_or_else(invalid_id)?;
      let (mut target, offset) = match text(row.mapping) {
        "addFilterBefore" => (filter.anchor, -1),
        "addFilterAfter" => (filter.anchor, 1),
        "addFilterAt" => (filter.anchor, 0),
        "addFilter" => (row.owner, 0),
        _ => continue,
      };
      // Only materialize a hierarchy for an unrecognized class anchor.
      for _ in 0..=self.metadata.len().min(128) {
        if text(target).is_empty() || target == NO_NAME { break; }
        if let Some(base) = standard_slot(text(target)).or_else(|| custom.get(&target).copied()) {
          let position = base + offset;
          filter.slot = U32::new(position.cast_unsigned());
          if !text(row.owner).is_empty() && text(row.mapping) != "addFilter" {
            custom.entry(row.owner).or_insert(position);
          }
          break;
        }
        let parents = parents.get_or_insert_with(|| self.metadata.iter()
          .filter(|m| m.parent != NO_NAME && text(m.parent) != "java/lang/Object")
          .map(|m| (m.name, m.parent)).collect::<HashMap<_, _>>());
        let Some(&parent) = parents.get(&target) else { break };
        target = parent;
      }
    }
    Ok(())
  }
}
