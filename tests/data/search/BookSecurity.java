// javac --release 21 -proc:none -g:none with Spring Security 6.3.3, Boot 3.3.4 and MVC 6.1.13.
// Package catalog/*.class in book-security.jar except for the independent BookConditions fixture.
package catalog;

import java.io.IOException;
import jakarta.servlet.*;
import org.springframework.context.annotation.*;
import org.springframework.core.annotation.Order;
import org.springframework.http.HttpMethod;
import org.springframework.security.config.annotation.web.builders.HttpSecurity;
import org.springframework.security.config.annotation.web.configuration.EnableWebSecurity;
import org.springframework.security.web.SecurityFilterChain;
import org.springframework.security.web.authentication.UsernamePasswordAuthenticationFilter;
import org.springframework.security.web.authentication.www.BasicAuthenticationFilter;
import org.springframework.security.web.csrf.CsrfFilter;
import org.springframework.security.web.util.matcher.AntPathRequestMatcher;
import org.springframework.security.web.util.matcher.RequestMatcher;
import org.springframework.web.servlet.config.annotation.EnableWebMvc;

class Step implements Filter {
  public void doFilter(ServletRequest request, ServletResponse response, FilterChain chain)
      throws IOException, ServletException {
    chain.doFilter(request, response);
  }
}
class Late extends Step {}
class Early extends Step {}
class Earlier extends Step {}
class Middle extends Step {}
class Fallback extends Step {}
class Label extends Step {}
class AllBooks extends Step {}
class Preview extends Step {}

@Configuration
@EnableWebSecurity
@EnableWebMvc
public class BookSecurity {
  private final Late late = new Late();

  @Bean
  SecurityFilterChain fallback(HttpSecurity http) throws Exception {
    return http.addFilterAfter(new Fallback(), BasicAuthenticationFilter.class).build();
  }

  @Bean
  @Order(10)
  SecurityFilterChain catalog(HttpSecurity http) throws Exception {
    return http.securityMatcher("/books/new", "/shelf/**")
        .addFilterAfter(new AllBooks(), CsrfFilter.class)
        .build();
  }

  @Bean("bookChain")
  @Order(-2)
  SecurityFilterChain books(HttpSecurity http) throws Exception {
    http.securityMatcher("/obsolete/**");
    var chain = http.securityMatcher("/books/**", "/authors/**");
    chain.addFilterAfter(late, BasicAuthenticationFilter.class);
    chain.addFilterAt(new Middle(), UsernamePasswordAuthenticationFilter.class);
    Early early = new Early();
    chain.addFilterBefore(early, CsrfFilter.class)
        .addFilterBefore(new Earlier(), Early.class);
    return http.build();
  }

  @Bean
  @Order(2)
  SecurityFilterChain labels(HttpSecurity http) throws Exception {
    return http.securityMatcher(AntPathRequestMatcher.antMatcher(HttpMethod.GET, "/labels/**"))
        .addFilterBefore(new Label(), BasicAuthenticationFilter.class).build();
  }

  @Bean
  @Order(3)
  SecurityFilterChain changes(HttpSecurity http) throws Exception {
    var matcher = new AntPathRequestMatcher("/labels/**", "POST");
    return http.securityMatcher(matcher)
        .addFilterAt(new Early(), BasicAuthenticationFilter.class)
        .addFilterAt(new Late(), BasicAuthenticationFilter.class).build();
  }

  @Bean
  @Profile("preview")
  @Order(-3)
  SecurityFilterChain preview(HttpSecurity http) throws Exception {
    return http.securityMatcher("/books/preview/**")
        .addFilterAfter(new Preview(), CsrfFilter.class).build();
  }
}

@Configuration
class BookConditions {
  @Bean
  @Order(-10)
  @org.springframework.boot.autoconfigure.security.ConditionalOnDefaultWebSecurity
  SecurityFilterChain automatic(HttpSecurity http) throws Exception {
    return http.build();
  }

  @Bean
  @Order(1)
  SecurityFilterChain events(HttpSecurity http) throws Exception {
    return http.securityMatcher("/events/**").addFilterBefore(eventFilter(), CsrfFilter.class).build();
  }

  @Bean
  Filter eventFilter() {
    return new Early();
  }

  @Bean
  @Order(1)
  SecurityFilterChain details(HttpSecurity http) throws Exception {
    return http.securityMatcher("/events/42").build();
  }

  @Bean
  @Order(10)
  SecurityFilterChain custom(HttpSecurity http, RequestMatcher matcher) throws Exception {
    return http.securityMatcher(matcher).build();
  }
}
